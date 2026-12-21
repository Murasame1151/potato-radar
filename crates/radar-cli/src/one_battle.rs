//! One battle of `serve`, from the lineup to the end of its live feed.
use crate::capture::{self, Capture};
use crate::cw;
use crate::feed::{LiveFeed, Plans, Poll};
use crate::serve::{replay_stamp, Served, Settle};
use crate::{map_id, models_dir};
use anyhow::Result;
use radar_core::plan_a::{self, seat};
use radar_core::relay::{self, Relay};
use radar_core::{arena, battle, cache, expected, fetch, game, history, live, seen, ships, upload, win};
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};
use tokio::sync::mpsc::UnboundedSender;

/// When a ship the catalogue lacks is asked for again, seconds after the attempt before: the failure seen on
/// 2026-12-11 was over half an hour later at the latest, and nobody watches the lineup past the first minute.
const SHIP_RETRY_SECS: [u64; 3] = [5, 15, 45];

enum TableUpdate {
    Ships(ships::Catalog),
    Expected(expected::ExpectedMap),
}

fn same_expected(a: &expected::ExpectedMap, b: &expected::ExpectedMap) -> bool {
    a.len() == b.len()
        && a.iter().all(|(k, v)| {
            b.get(k).is_some_and(|o| {
                v.damage.to_bits() == o.damage.to_bits()
                    && v.frags.to_bits() == o.frags.to_bits()
                    && v.win_rate.to_bits() == o.win_rate.to_bits()
            })
        })
}

fn live_lines(state: &Mutex<Served>, tail: &Option<String>) -> Vec<String> {
    let mut live = state.lock().unwrap().live.clone();
    live.extend(tail.iter().cloned());
    live
}

/// One battle, published to `/battle` as its data lands. Each `PlayerView::pending` names what that row still
/// waits for, `BattleView::pending` what any row does:
///   1. the lineup, with the stats of players seen in the last 7 days as they were then. No network: a ship missing
///      from the catalogue on disk has a placeholder name, and expected values older than a day still score;
///   2. each other player's stats, score and karma as that player's lookup finishes, with seven-day stats arriving
///      independently on a client of their own. The completed catalogue and new expected values correct every row;
///   3. the win rate once all of these are in (seven-day stats aside). The live feed starts then, and late
///      seven-day stats keep filling in beside it;
///   4. beside the live feed, everyone who came from the cache is asked for again (`fetch::Plan::refresh`; nothing
///      shows it), and so are players whose lookup failed (`fetch::Refetch`, or the refresh button): as they land
///      the averages, the win rate and what the live model starts from are recomputed.
///
/// Returns when the live feed is over and nothing is being fetched; while players are still missing it stays
/// for the refresh button until `next_battle`.
pub(crate) trait UrgentSender: Send + Sync + 'static {
    fn can_send(&self) -> bool;
    fn send_urgent(&self, region: game::Region, players: Vec<relay::UrgentPlayer>) -> std::pin::Pin<Box<dyn std::future::Future<Output = relay::UrgentOutcome> + Send + '_>>;
}

impl UrgentSender for Relay {
    fn can_send(&self) -> bool {
        !self.resting() && self.urgent_wait() == 0
    }

    fn send_urgent(&self, region: game::Region, players: Vec<relay::UrgentPlayer>) -> std::pin::Pin<Box<dyn std::future::Future<Output = relay::UrgentOutcome> + Send + '_>> {
        Box::pin(self.urgent(region, players))
    }
}

/// How long into a battle's lookups real players may still be missing before its urgent request goes out for them.
const URGENT_AFTER: Duration = Duration::from_secs(10);

/// without stats, or `URGENT_AFTER` into the lookups with real players still missing, for every one missing then.
/// While it is out, an asked row whose own lookup has ended without stats waits for it showing 「服务器代查中」; the
/// answer fills the asked rows still missing, and a row's own lookup landing later with stats replaces what it filled.
struct Urgent {
    /// None once the request has gone out, or may not
    sender: Option<Arc<dyn UrgentSender>>,
    due: Instant,
    /// the `due` timer has gone off (once, even when the loop looked late)
    fired: bool,
    asked: Vec<(usize, relay::UrgentPlayer)>,
    out: bool,
    /// rows waiting for the answer, with the error each showed before it
    held: Vec<(usize, Option<String>)>,
    /// rows the answer filled
    filled: Vec<usize>,
    /// of those, rows whose own lookup was still running: the battle's lookups are not over before they land
    in_flight: Vec<usize>,
    /// true when sent at battle start for RU proactive assist (no local stats lookup was started yet)
    deferred: bool,
    job: tokio::task::JoinSet<()>,
}

impl Urgent {
    fn new(sender: Option<Arc<dyn UrgentSender>>, arena: &arena::Arena) -> Self {
        // Any PvE mode (`pve`, `pve_premade`, `pve_tutorial`, ...) skips urgent requests.
        let sender = sender.filter(|_| !arena::pve_group(arena.match_group.as_deref()));
        Self { sender, due: Instant::now() + URGENT_AFTER, fired: false, asked: Vec::new(), out: false, held: Vec::new(), filled: Vec::new(), in_flight: Vec::new(), deferred: false, job: tokio::task::JoinSet::new() }
    }

    /// Every row's own stats lookup is over, the rows the answer filled ahead of theirs included.
    fn lookups_over(&self, players: &[fetch::RawPlayer]) -> bool {
        self.in_flight.is_empty() && !players.iter().any(|p| p.waits("stats"))
    }

    /// Whether the `due` timer still matters.
    fn timed(&self) -> bool {
        self.sender.is_some() && !self.fired
    }

    /// Stops sending urgent requests once the initial lookups end.
    fn finish_initial(&mut self) {
        self.sender = None;
    }

    /// For Lesta (`Region::Ru`), fires `/v1/urgent` immediately at battle start for all non-bot `need_stats` rows
    /// instead of starting local `vortex.korabli.su` stats lookups right away.
    fn send_ru_assist(&mut self, players: &[fetch::RawPlayer], need_stats: &[bool], region: game::Region) -> Option<tokio::sync::oneshot::Receiver<relay::UrgentOutcome>> {
        if region != game::Region::Ru {
            return None;
        }
        if !self.sender.as_ref()?.can_send() {
            return None;
        }
        let ask_rows = relay::urgent_assist_players(region, players, need_stats);
        if ask_rows.is_empty() {
            return None;
        }
        let u = self.sender.take()?;
        (self.asked, self.out, self.deferred) = (ask_rows, true, true);
        let ask: Vec<relay::UrgentPlayer> = self.asked.iter().map(|(_, u)| u.clone()).collect();
        eprintln!("莱服由服务器主动代拉 {} 人", ask.len());
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.job.spawn(async move { drop(tx.send(u.send_urgent(region, ask).await)) });
        Some(rx)
    }

    /// Sends the request when it is time; the answer comes through the receiver.
    fn send_when_due(&mut self, players: &mut [fetch::RawPlayer], region: game::Region) -> Option<tokio::sync::oneshot::Receiver<relay::UrgentOutcome>> {
        self.sender.as_ref()?;
        let missing = relay::urgent_players(region, players);
        let due = self.fired || Instant::now() >= self.due;
        let service_failed = missing.iter().any(|(i, _)| players[*i].status == fetch::Status::Unavailable && !players[*i].waits("stats"));
        let lookups_done = !players.iter().any(|p| p.waits("stats"));
        if missing.is_empty() || (!due && !service_failed && !lookups_done) {
            return None;
        }
        if !self.sender.as_ref()?.can_send() {
            return None;
        }
        let u = self.sender.take()?;
        (self.asked, self.out) = (missing, true);
        for i in 0..players.len() {
            self.hold(players, i);
        }
        let ask: Vec<relay::UrgentPlayer> = self.asked.iter().map(|(_, u)| u.clone()).collect();
        eprintln!("发起紧急代查 {} 人", ask.len());
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.job.spawn(async move { drop(tx.send(u.send_urgent(region, ask).await)) });
        Some(rx)
    }

    /// While the answer is awaited, an asked row whose own lookup has ended without stats waits for it.
    fn hold(&mut self, players: &mut [fetch::RawPlayer], i: usize) {
        let p = &mut players[i];
        if !self.out || p.waits("stats") || !matches!(p.status, fetch::Status::Unavailable | fetch::Status::NotFound) || !self.asked.iter().any(|(j, _)| *j == i) {
            return;
        }
        self.held.push((i, p.error.clone()));
        p.pending.extend(["stats".to_string(), "urgent".to_string()]);
        p.error = Some("服务器代查中".into());
    }

    /// A row's own lookup landing (not a refresh): a failure leaves what the answer filled, stats replace it. False when
    /// the row stays as it was.
    fn land(&mut self, players: &mut [fetch::RawPlayer], i: usize, update: fetch::Update, aged: &mut Vec<(usize, u64)>) -> bool {
        if let fetch::Update::Stats(fresh) = &update {
            self.in_flight.retain(|j| *j != i);
            if let Some(at) = self.filled.iter().position(|j| *j == i) {
                if !matches!(fresh.status, fetch::Status::Ready | fetch::Status::Hidden) {
                    return false;
                }
                self.filled.swap_remove(at);
                aged.retain(|(idx, _)| *idx != i);
                // B4: fields supplied only by the urgent answer (karma, deep, clan, base_xp) must not leak onto the row's own lookup.
                (players[i].karma, players[i].deep, players[i].clan, players[i].base_xp) = (None, None, None, None);
            }
        }
        players[i].apply(update);
        self.hold(players, i);
        true
    }

    /// The rows waiting for the answer stop waiting, with their error back where it brought nothing. True when any did.
    fn release(&mut self, players: &mut [fetch::RawPlayer]) -> bool {
        self.out = false;
        let any = !self.held.is_empty();
        for (i, error) in self.held.drain(..) {
            players[i].pending.retain(|w| w != "stats" && w != "urgent");
            if matches!(players[i].status, fetch::Status::Unavailable | fetch::Status::NotFound) {
                players[i].error = error;
            }
        }
        any
    }

    /// What came back (Err: nothing will): the rows it filled, with the age of each.
    fn answer(&mut self, got: Result<relay::UrgentOutcome, impl Sized>, players: &mut [fetch::RawPlayer], opts: fetch::Options) -> Vec<(usize, u64)> {
        self.release(players);
        let deferred = std::mem::take(&mut self.deferred);
        let looking: Vec<usize> = self.asked.iter().map(|(i, _)| *i).filter(|i| players[*i].waits("stats")).collect();
        let filled = match got {
            Ok(relay::UrgentOutcome::Answer(ans)) => relay::apply_urgent(&ans, &self.asked, players, opts),
            Ok(relay::UrgentOutcome::Limited(wait)) => {
                eprintln!("紧急代查冷却中，还需等 {wait}s");
                Vec::new()
            }
            Ok(relay::UrgentOutcome::Failed) | Err(_) => {
                eprintln!("紧急代查没拿到结果");
                Vec::new()
            }
        };
        if !deferred {
            self.filled.extend(filled.iter().map(|(i, _)| *i));
            self.in_flight.extend(filled.iter().map(|(i, _)| *i).filter(|i| looking.contains(i)));
        }
        if !filled.is_empty() {
            eprintln!("紧急代查补上 {} 人", filled.len());
        }
        filled
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RegionSource {
    Forced,
    Detected,
    Guessed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RosterWait {
    None,
    Vote,
    Complete,
    Aliases,
}

pub(crate) async fn one_battle(file: &Path, arena: arena::Arena, region: game::Region, region_source: RegionSource, data: &Path, opts: fetch::Options, personal: bool, plans: Option<&Plans>, relay: Option<&Arc<Relay>>, uploads: &[String], state: &Arc<Mutex<Served>>, log_dir: &Path, settle: &mut Settle, next_battle: impl FnMut() -> bool) -> Result<game::Region> {
    let clients = fetch::Clients::new()?;
    let urgent = relay.map(|r| Arc::clone(r) as Arc<dyn UrgentSender>);
    one_battle_with(file, arena, region, region_source, data, opts, personal, plans, relay, urgent, uploads, state, log_dir, settle, next_battle, clients, |clients, region, plan, opts, tx, refresh| async move {
        let report = |i, update| drop(tx.send((i, update, refresh)));
        if !refresh && !clients.refresh_stats().is_empty() {
            fetch::fetch_opening(&clients, region, &plan, opts, clients.refresh_stats(), report).await;
        } else {
            fetch::fetch_progressive(&clients, region, &plan, opts, report).await;
        }
    })
    .await
}

#[allow(clippy::too_many_arguments)]
async fn one_battle_with<F, Fut>(file: &Path, arena: arena::Arena, region: game::Region, region_source: RegionSource, data: &Path, opts: fetch::Options, personal: bool, plans: Option<&Plans>, relay: Option<&Arc<Relay>>, urgent: Option<Arc<dyn UrgentSender>>, uploads: &[String], state: &Arc<Mutex<Served>>, log_dir: &Path, settle: &mut Settle, mut next_battle: impl FnMut() -> bool, mut clients: fetch::Clients, mut fetch_fn: F) -> Result<game::Region>
where
    F: FnMut(fetch::Clients, game::Region, Arc<fetch::Plan>, fetch::Options, UnboundedSender<(usize, fetch::Update, bool)>, bool) -> Fut,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let started = Instant::now();
    let secs = || started.elapsed().as_secs_f64();
    let opts = opts.of(&arena);
    let expected_file = data.join("expected.json");
    // what is on disk, until the network has completed it; the realm by the client's version, which a guessed region
    // (resolved from the roster only below) cannot get wrong
    let mut catalog = ships::Catalog::load_for(Some(data.join("ships-extra.json")), arena.lesta());
    let mut expected = expected::cached(&expected_file).unwrap_or_default();
    let ids: Vec<String> = arena.vehicles.iter().map(|v| v.ship_id.clone()).collect();
    let mut cache = cache::PlayerCache::load(Some(data.join("players.json")));
    let has_aliases = arena.vehicles.iter().any(|v| arena::is_streamer_alias(&v.name));
    let wait = if cw::is_wg_cw(&arena, region) {
        RosterWait::Complete
    } else {
        let base = initial_roster_wait(region, region_source);
        if base == RosterWait::None && region.is_wg() && has_aliases {
            RosterWait::Aliases
        } else {
            base
        }
    };
    let raw_accounts = roster_ids_wait(&arena, data, file, wait).await;
    eprintln!("录像名单里的账号编号 {} 个 | {:.1}s", raw_accounts.values().filter(|e| e.human.is_some()).count(), secs());
    let passed = region;
    let (region, mut accounts, dropped) = resolve_battle_roster(passed, region_source, &arena, raw_accounts);
    let pending_vote = needs_vote(region_source, region, &arena, &accounts);
    if region != passed {
        eprintln!("按录像名单账号把本局区服从 {:?} 改为 {:?}", passed, region);
    }
    if dropped > 0 {
        eprintln!("录像名单丢弃非 {:?} 区服账号 {dropped} 个", region);
    }
    if region == game::Region::Cn && passed != game::Region::Cn && !roster_ready(&arena, &accounts) {
        let before = human_ids(&accounts);
        let mut refreshed = roster_ids(&arena, data, file, game::Region::Cn).await;
        let dropped = keep_realm_accounts(region, &mut refreshed);
        if dropped > 0 {
            eprintln!("录像名单丢弃非 {:?} 区服账号 {dropped} 个", region);
        }
        if human_ids(&refreshed) >= before {
            accounts = refreshed;
        }
        let humans = arena.vehicles.iter().filter(|v| !arena.bot_vehicle(v)).count();
        eprintln!("切到国服后补等录像名单：账号编号 {before} -> {} / {humans} | {:.1}s", human_ids(&accounts), secs());
    }
    let cw = cw::is_wg_cw(&arena, region);
    let mut plan = cache.live_plan(region, &arena, opts, &accounts);
    let cw_stats_ok = !cw || cw::all_in_region(&arena, &plan.players, region);
    let stats_relay = relay;
    let stats_urgent = urgent.filter(|_| cw_stats_ok);
    // The shared cache first, waited for HEDGE_MS at most from spawn, HEARD_MS once the server has said it has the list
    // (skipped while resting / hedge-resting, though the lookup still runs for its late ticket and verification tasks):
    // publish the local-cache lineup immediately so slow or down cache servers do not delay it, then wait up to the
    // deadline before starting own fetches. What it has fresh is not fetched, what it has older is shown like a row from
    let asked_at = tokio::time::Instant::now();
    let hedge_deadline = stats_relay.is_some_and(|r| !r.resting() && !r.hedge_resting()).then(|| asked_at + Duration::from_millis(relay::HEDGE_MS));
    let mut relay_slots: Vec<RelaySlot> = stats_relay
        .map(|r| {
            relay_buckets(region, cw, &plan.players)
                .into_iter()
                .map(|(target, ids)| {
                    let clans = if opts.mode == plan_a::Mode::Full { ids.clone() } else { Vec::new() };
                    let most_tasks = if target == region { relay::MOST_TASKS } else { 0 };
                    let (heard_tx, heard) = tokio::sync::oneshot::channel();
                    let r = r.clone();
                    let vortex = clients.vortex.clone();
                    let job = tokio::spawn(async move {
                        let mut answer = r.lookup_heard(target, ids, clans, Vec::new(), most_tasks, Some(heard_tx)).await;
                        // the verification tasks it brought, one at a time beside this battle's own lookups and through their client
                        let tasks = answer.as_mut().map(|a| std::mem::take(&mut a.tasks)).unwrap_or_default();
                        if !tasks.is_empty() {
                            let r = r.clone();
                            tokio::spawn(async move { r.check(&vortex, target, tasks).await });
                        }
                        answer
                    });
                    RelaySlot {
                        region: target,
                        heard: Some(heard),
                        late: Some(job),
                        ticket: None,
                        sink: Some(Arc::new(Mutex::new(relay::Sink::default()))),
                        heard_ok: false,
                    }
                })
                .collect()
        })
        .unwrap_or_default();

    // what the local table has seen of each account before this battle; shown for hidden profiles
    let seen = seen::before(data, &replay_stamp(arena.date_time.as_deref().unwrap_or_default()));
    // ranked battles: the solo and ranked numbers, by account id, once they have come (`fetch::ranked`)
    let ranked = std::cell::RefCell::new(HashMap::<String, fetch::ranked::Ranked>::new());
    let build = |players: &[fetch::RawPlayer], catalog: &ships::Catalog, expected: &expected::ExpectedMap| {
        let mut view = battle::build(&arena, region, players.to_vec(), catalog, expected);
        for p in view.allies.players.iter_mut().chain(&mut view.enemies.players) {
            let found = p.account_id.as_ref().and_then(|id| ranked.borrow().get(id).cloned());
            fetch::ranked::attach(p, found);
        }
        let ship = |id: u64| {
            let s = catalog.get(&id.to_string());
            let expected_damage = expected.get(&s.id).map_or(0.0, |e| e.damage);
            seen::ShipFacts { expected_damage, tier: s.tier as f64, class: seen::class(&s.kind) }
        };
        for p in view.allies.players.iter_mut().chain(&mut view.enemies.players) {
            p.seen = p.account_id.as_ref().and_then(|id| seen.get(&id.parse().ok()?).cloned());
            if let Some(s) = p.seen.as_mut() {
                s.pr = seen::models().estimate(&s.facts, seen::class(&p.ship.kind), ship);
            }
        }
        view
    };
    // until the win rate exists the view says that it waits for "stats", even when every row has come from the cache
    let first = |players: &[fetch::RawPlayer], catalog: &ships::Catalog, expected: &expected::ExpectedMap| {
        let mut view = build(players, catalog, expected);
        if !view.pending.iter().any(|what| what == "stats") {
            view.pending.insert(0, "stats".into());
        }
        view
    };
    let publish = |view: &battle::BattleView| -> Result<String> {
        let battle = serde_json::to_string(view)?;
        state.lock().unwrap().battle = Some(battle.clone());
        Ok(battle)
    };
    let initial = plan.clone().marked();
    let lineup = first(&initial.players, &catalog, &expected);
    let battle = serde_json::to_string(&lineup)?;
    {
        let mut current = state.lock().unwrap();
        let generation = current.generation.wrapping_add(1);
        // For WG clan battles and cross-server WG battles /recent7 must resolve each account separately.
        *current = Served { generation, battle: Some(battle), fetching: true, region: (!cw && !cw::has_foreign_wg(&plan.players, region)).then_some(region), pending_vote, ..Default::default() };
    }
    /// `Served::fetching` goes back to false however this battle ends: the replay import waits for it.
    struct Fetching<'a>(&'a Mutex<Served>);
    impl Drop for Fetching<'_> {
        fn drop(&mut self) {
            self.0.lock().unwrap_or_else(|e| e.into_inner()).fetching = false;
        }
    }
    let _fetching = Fetching(state);
    eprintln!("{} | {:?} | {} | {} 人 | 阵容 {:.1}s", lineup.date_time, region, lineup.map, arena.vehicles.len(), secs());

    let mut answers = Vec::new();
    if let (Some(r), Some(deadline)) = (stats_relay, hedge_deadline) {
        if !relay_slots.is_empty() {
            let (got, timed_out) = wait_for_slots(&mut relay_slots, asked_at, deadline).await;
            answers = got;
            if !answers.is_empty() {
                r.hedged(true);
            } else if timed_out {
                r.hedged(false);
            }
        }
    }
    let mut shared = relay::Round::default();
    let mut seen_idx = HashSet::new();
    for a in &answers {
        let part = relay::round(a, &plan.players, opts);
        for item in part.fresh {
            if seen_idx.insert(item.0) {
                shared.fresh.push(item);
            }
        }
        for item in part.shown {
            if seen_idx.insert(item.0) {
                shared.shown.push(item);
            }
        }
    }
    let mut changed = false;
    for (i, row) in shared.shown {
        if plan.need_stats[i] {
            (plan.players[i], plan.need_stats[i]) = (row, false);
            changed = true;
        }
    }
    let mut fetch_plan = plan.clone();
    for (i, row, _) in &shared.fresh {
        fetch_plan.need_stats[*i] = false;
        // sync the adopted fresh row so opening extras never judge against stale local-cache fields
        fetch_plan.players[*i].apply(fetch::Update::Stats(row.clone()));
        let p = &fetch_plan.players[*i];
        let need_karma = opts.karma && p.status == fetch::Status::Ready && p.karma.is_none();
        let need_deep = opts.mode == plan_a::Mode::Full && matches!(p.status, fetch::Status::Ready | fetch::Status::Hidden) && p.deep.is_none();
        let need_clan = opts.mode == plan_a::Mode::Full && matches!(p.status, fetch::Status::Ready | fetch::Status::Hidden) && p.clan.is_none();
        let need_yuyuko = opts.yuyuko && fetch_plan.need_extras[*i];
        let need_extras = p.account_id.is_some() && (need_karma || need_deep || need_clan || need_yuyuko);
        fetch_plan.need_extras[*i] = need_extras;
        plan.need_extras[*i] = need_extras;
        // as good as a lookup, also over a row of the local cache: kept as one (`keep`), and not refreshed
        plan.need_stats[*i] = true;
    }
    let refresh_plan = plan.refresh(opts);
    let refresh_stats = refresh_plan.as_ref().map(|r| r.need_stats.clone()).unwrap_or_else(|| vec![false; plan.players.len()]);
    for (i, &deferred) in refresh_stats.iter().enumerate() {
        if deferred && !opts.yuyuko {
            fetch_plan.need_extras[i] = false;
            plan.need_extras[i] = false;
        }
    }
    clients.begin_battle(refresh_stats);
    let plan = Arc::new(plan.marked());
    let fetch_plan = fetch_plan.marked();
    let now_adopted = Instant::now();
    let mut aged: Vec<(usize, u64)> = shared.fresh.iter().map(|(i, _, age)| (*i, *age)).collect();
    let mut aged_at: HashMap<usize, Instant> = shared.fresh.iter().map(|(i, _, _)| (*i, now_adopted)).collect();
    let mut dirty_stats = plan.need_stats.clone();
    let mut dirty_meta = vec![false; plan.players.len()];
    if !shared.fresh.is_empty() {
        eprintln!("共享缓存给了 {} 人 | {:.1}s", shared.fresh.len(), secs());
        changed = true;
    }
    let mut players = fetch_plan.players.clone();
    if changed {
        publish(&first(&players, &catalog, &expected))?;
    }

    // The lookups run on their own task and report each player through this channel: rows fill while the
    // rest of this function waits for other things, and seven-day stats keep arriving after the live feed has started.
    // Both end with this function, so nothing can reach the next battle or take request slots beside it.
    let sinks: Vec<(game::Region, Arc<Mutex<relay::Sink>>)> = relay_slots.iter().filter_map(|s| Some((s.region, s.sink.clone()?))).collect();
    let sink_for = |target: game::Region| sinks.iter().find(|(r, _)| *r == target).map(|(_, s)| s.clone());
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut lookups = tokio::task::JoinSet::new();
    let mut start = |lookups: &mut tokio::task::JoinSet<()>, plan: Arc<fetch::Plan>, refresh: bool| {
        if cw {
            let (plans, unresolved) = cw::split_plan(&plan);
            if !refresh {
                for i in unresolved {
                    if plan.need_stats[i] {
                        drop(tx.send((i, fetch::Update::Stats(cw::unresolved_row(&plan.players[i])), false)));
                    }
                    if plan.need_extras[i] {
                        drop(tx.send((i, fetch::Update::Extras(None, None), false)));
                    }
                }
            }
            for (target, sub) in plans {
                let mut sub_clients = clients.clone();
                sub_clients.sink = sink_for(target);
                lookups.spawn(fetch_fn(sub_clients, target, Arc::new(sub), opts, tx.clone(), refresh));
            }
        } else {
            let mut sub = (*plan).clone();
            suppress_unresolved_aliases(&mut sub, region, refresh, &tx);
            if cw::has_foreign_wg(&sub.players, region) {
                for (target, bucket) in cw::split_wg_plan(region, &sub) {
                    let mut sub_clients = clients.clone();
                    sub_clients.sink = sink_for(target);
                    lookups.spawn(fetch_fn(sub_clients, target, Arc::new(bucket), opts, tx.clone(), refresh));
                }
            } else {
                let mut sub_clients = clients.clone();
                sub_clients.sink = sink_for(region);
                lookups.spawn(fetch_fn(sub_clients, region, Arc::new(sub), opts, tx.clone(), refresh));
            }
        }
    };
    let mut urgent = Urgent::new(stats_urgent, &arena);
    let mut urgent_rx = (!cw).then(|| urgent.send_ru_assist(&players, &fetch_plan.need_stats, region)).flatten();
    let mut deferred_ru_fetch = if urgent_rx.is_some() {
        Some(fetch_plan)
    } else {
        start(&mut lookups, Arc::new(fetch_plan), false);
        None
    };

    // Ship catalog completion and expected-value refresh run as two independent battle-scoped tasks so neither blocks
    // pre-battle forecasts, live feeds, or the other table. Dropping `table_jobs` on next battle cancels both.
    let (table_tx, mut table_rx) = tokio::sync::mpsc::unbounded_channel::<TableUpdate>();
    let mut table_jobs = tokio::task::JoinSet::new();
    let initial_missing = catalog.missing(&ids).len();
    if initial_missing > 0 && arena.lesta() {
        eprintln!("莱服船表里缺 {initial_missing} 条船，不查 WG 百科，按相似的船顶替");
    } else if initial_missing > 0 {
        let (mut cat, wg, ids_c, tx_c) = (catalog.clone(), clients.wg.clone(), ids.clone(), table_tx.clone());
        table_jobs.spawn(async move {
            let mut left = initial_missing;
            for wait in std::iter::once(0).chain(SHIP_RETRY_SECS.iter().copied()) {
                if wait > 0 {
                    tokio::time::sleep(Duration::from_secs(wait)).await;
                }
                if let Err(e) = cat.fill_missing(&wg, region, &ids_c).await {
                    eprintln!("船表补全失败: {e:#}");
                }
                let now = cat.missing(&ids_c).len();
                if now < left {
                    let _ = tx_c.send(TableUpdate::Ships(cat.clone()));
                }
                left = now;
                if left == 0 {
                    return;
                }
                if wait == 0 {
                    eprintln!("船表里缺 {left} 条船，过 {} 秒再查", SHIP_RETRY_SECS[0]);
                }
            }
            eprintln!("船表里仍缺 {left} 条船，这一局不再查");
        });
    }
    {
        let (wg, exp_file, tx_c) = (clients.wg.clone(), expected_file.clone(), table_tx);
        table_jobs.spawn(async move {
            match expected::load(&wg, &exp_file).await {
                Ok(map) if !map.is_empty() => {
                    let _ = tx_c.send(TableUpdate::Expected(map));
                }
                Ok(_) => {}
                Err(e) => eprintln!("期望值获取失败，本次不算综合分: {e:#}"),
            }
        });
    }

    let failed = |players: &[fetch::RawPlayer]| players.iter().filter(|p| p.status == fetch::Status::Unavailable).count();
    // for the timing lines: the first row of each kind to land
    let (mut first_stats, mut first_extras) = (None::<f64>, None::<f64>);
    fn note(update: &fetch::Update, at: f64, stats: &mut Option<f64>, extras: &mut Option<f64>) {
        let first = if matches!(update, fetch::Update::Stats(_)) { stats } else { extras };
        first.get_or_insert(at);
    }

    // rows as they land, at most four publishes a second (the UI polls once a second)
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut dirty = false;
    // rows waiting for the urgent answer alone do not hold the win rate up; neither do slow ship/expected tables
    let looking = |players: &[fetch::RawPlayer]| players.iter().any(|p| p.waits("stats") && !p.waits("urgent"));
    while looking(&players) || deferred_ru_fetch.is_some() {
        tokio::select! {
            Some(upd) = table_rx.recv() => {
                match upd {
                    TableUpdate::Ships(found) => {
                        if found.missing(&ids).len() < catalog.missing(&ids).len() {
                            catalog = found;
                            dirty = true;
                        }
                    }
                    TableUpdate::Expected(map) => {
                        if !map.is_empty() && !same_expected(&expected, &map) {
                            expected = map;
                            dirty = true;
                        }
                    }
                }
            }
            Some((i, update, _)) = rx.recv() => {
                if matches!(update, fetch::Update::Clan { .. }) {
                    let before = players[i].clan.clone();
                    players[i].apply(update);
                    if players[i].clan != before {
                        dirty = true;
                        dirty_meta[i] = true;
                    }
                } else {
                    let is_stats = matches!(update, fetch::Update::Stats(_));
                    note(&update, secs(), &mut first_stats, &mut first_extras);
                    if urgent.land(&mut players, i, update, &mut aged) {
                        if is_stats {
                            dirty_stats[i] = true;
                            aged_at.remove(&i);
                        } else {
                            dirty_meta[i] = true;
                        }
                        dirty = true;
                    }
                    urgent_rx = urgent_rx.or_else(|| urgent.send_when_due(&mut players, region));
                    dirty |= urgent_rx.is_some();
                }
            }
            _ = tokio::time::sleep_until(urgent.due.into()), if urgent.timed() => {
                urgent.fired = true;
                urgent_rx = urgent_rx.or_else(|| urgent.send_when_due(&mut players, region));
                dirty = true;
            }
            got = async { urgent_rx.as_mut().expect("guarded").await }, if urgent_rx.is_some() => {
                urgent_rx = None;
                let now_urgent = Instant::now();
                let filled = urgent.answer(got, &mut players, opts);
                for &(i, age) in &filled {
                    dirty_stats[i] = true;
                    aged.push((i, age));
                    aged_at.insert(i, now_urgent);
                }
                if let Some(mut fallback_plan) = deferred_ru_fetch.take() {
                    for &(i, _) in &filled {
                        fallback_plan.need_stats[i] = false;
                        fallback_plan.players[i] = players[i].clone();
                        let p = &fallback_plan.players[i];
                        let need_karma = opts.karma && p.status == fetch::Status::Ready && p.karma.is_none();
                        let need_deep = opts.mode == plan_a::Mode::Full && matches!(p.status, fetch::Status::Ready | fetch::Status::Hidden) && p.deep.is_none();
                        let need_clan = opts.mode == plan_a::Mode::Full && matches!(p.status, fetch::Status::Ready | fetch::Status::Hidden) && p.clan.is_none();
                        let need_yuyuko = opts.yuyuko && fallback_plan.need_extras[i];
                        let need_extras = p.account_id.is_some() && (need_karma || need_deep || need_clan || need_yuyuko);
                        fallback_plan.need_extras[i] = need_extras;
                        if need_extras {
                            if !players[i].waits("extras") {
                                players[i].pending.push("extras".into());
                            }
                        } else {
                            players[i].pending.retain(|w| w != "extras");
                        }
                    }
                    if fallback_plan.need_stats.iter().any(|&n| n) || fallback_plan.need_extras.iter().any(|&n| n) {
                        start(&mut lookups, Arc::new(fallback_plan), false);
                    }
                }
                dirty = true;
            }
            _ = tick.tick(), if dirty => {
                publish(&first(&players, &catalog, &expected))?;
                dirty = false;
            }
        }
    }
    while let Ok(upd) = table_rx.try_recv() {
        match upd {
            TableUpdate::Ships(found) => {
                if found.missing(&ids).len() < catalog.missing(&ids).len() {
                    catalog = found;
                }
            }
            TableUpdate::Expected(map) => {
                if !map.is_empty() && !same_expected(&expected, &map) {
                    expected = map;
                }
            }
        }
    }
    urgent.finish_initial();
    let mut win = win::WinProbability::default();
    let render = |players: &[fetch::RawPlayer], win: &win::WinProbability, catalog: &ships::Catalog, expected: &expected::ExpectedMap| {
        let mut view = build(players, catalog, expected);
        view.win = win.clone();
        view
    };

    // every player's stats are in: the win rates, and the log (this view has everything the predictions depend on)
    let mut view = render(&players, &win, &catalog, &expected);
    // rows waiting for the urgent answer alone wait in their own row, not the whole panel
    view.pending.retain(|what| what != "stats");
    // no roster yet, so everyone counts as solo until the live feed has read it
    let plan_a = plans.map(|p| p.mode);
    let mut session = seat::Session::from_history(log_dir, &data.join("history-results.json"), &expected, &view.date_time);
    let predict = |view: &battle::BattleView, session: &seat::Session| prediction(plan_a, &for_models(view), map_id(&arena), session, personal.then_some(data));
    let (first_win, branch) = predict(&view, &session);
    win = first_win;
    view.win = win.clone();
    let mut battle = publish(&view)?;
    let uploading = relay.is_some() && arena.match_group.as_deref().is_some_and(|g| uploads.iter().any(|u| u == g));
    let log_file = log_path(log_dir, &arena, &view.date_time, uploading);
    // what the models are given of everyone, kept beside the battle: the personal correction learns from this alone
    let seats_of = |view: &battle::BattleView, session: &seat::Session| serde_json::to_string(&seat::plan_view(&for_models(view), session)).unwrap_or_else(|_| "null".into());
    let mut seats = seats_of(&view, &session);
    let record_to_disk = arena.recorded() || uploading && arena::operation(arena.match_group.as_deref());
    let mut capture = Capture::new(&arena, region, "live", plan_a, personal, &catalog, &expected);
    capture.snapshot(&seats, capture::history(&players, &arena, &catalog), win.margin, None, 0, branch);
    let (log_file, mut log) = if record_to_disk {
        match check_log_dir(data, &log_file).and_then(|()| write_log(&log_file, &battle, &seats, &[], &capture.data)) {
            Ok(file) => (Some(log_file), Some(file)),
            Err(e) => {
                eprintln!("留底没写进去，本局只显示不留底: {e:#}");
                (None, None)
            }
        }
    } else {
        (None, None)
    };
    if let Some(r) = relay.filter(|_| log_file.is_some() && uploading && (arena.recorded() || arena::operation(arena.match_group.as_deref()))) {
        let head = serde_json::from_str::<serde_json::Value>(&format!("{{\"battle\":{battle}}}")).ok();
        let told = head.and_then(|h| upload::registration(&h, arena.match_group.as_deref()?, region.code()));
        if let Some(told) = told {
            let r = r.clone();
            tokio::spawn(async move { r.register(told).await });
        }
    }
    let keep = async |cache: &mut cache::PlayerCache,
                players: &[fetch::RawPlayer],
                dirty_stats: &mut [bool],
                dirty_meta: &mut [bool],
                aged: &mut Vec<(usize, u64)>,
                aged_at: &mut HashMap<usize, Instant>,
                extras_done: bool| {
        let mut save_plan = (*plan).clone();
        save_plan.need_stats = dirty_stats.to_vec();
        if cw {
            cache.store_wg_clan(&save_plan, players, opts, extras_done);
        } else {
            cache.store(region, &save_plan, players, opts, extras_done);
        }
        // Per-realm cache entries (mixed WG battles key foreign rows by their real WG realm).
        for (i, p) in players.iter().enumerate() {
            let ok = matches!(p.status, fetch::Status::Ready | fetch::Status::Hidden);
            if save_plan.need_stats[i] && ok {
                dirty_stats[i] = false;
                dirty_meta[i] = false;
                if let Some(pos) = aged.iter().position(|(idx, _)| *idx == i) {
                    let (_, age) = aged.remove(pos);
                    let elapsed = aged_at.remove(&i).map_or(0, |t| t.elapsed().as_secs());
                    let backdate_region = if cw || region.is_wg() { p.wg_region().unwrap_or(region) } else { region };
                    cache.backdate(backdate_region, &p.name, age.saturating_add(elapsed));
                }
            } else if dirty_meta[i] && ok {
                let target = if cw { p.wg_region() } else if region.is_wg() { p.wg_region().or(Some(region)) } else { Some(region) };
                if let Some(target) = target {
                    cache.refreshed(target, p, opts, false);
                }
                dirty_meta[i] = false;
            }
        }
        let mut moved = std::mem::replace(cache, cache::PlayerCache::load(None));
        let (saved, res) = tokio::task::spawn_blocking(move || {
            let r = moved.merge_save();
            (moved, r)
        })
        .await
        .unwrap_or_else(|e| (cache::PlayerCache::load(None), Err(e.into())));
        *cache = saved;
        if let Err(e) = res {
            eprintln!("玩家缓存保存失败: {e:#}");
        }
    };
    keep(&mut cache, &players, &mut dirty_stats, &mut dirty_meta, &mut aged, &mut aged_at, false).await;
    send_up_all(stats_relay, &mut relay_slots, lookups.is_empty()).await;
    let vs = clients.vortex.stats();
    eprintln!(
        "战绩和赛前 {win:?} | 第一行 {:.1}s，全部 {:.1}s，没拉到 {} 人 | vortex 主 {} 备 {} 重试 {} 峰值 {}",
        first_stats.unwrap_or_default(),
        secs(),
        failed(&players),
        vs.primary,
        vs.backup,
        vs.retries,
        vs.peak,
    );

    // who came from the cache is brought up to date now that nobody is waiting; `refreshing` = answers still to come
    let mut refreshing = 0;
    if let Some(mut plan) = refresh_plan {
        if cw {
            for (i, p) in plan.players.iter().enumerate() {
                if p.wg_region().is_none() {
                    plan.need_stats[i] = false;
                    plan.need_extras[i] = false;
                }
            }
        } else if region.is_wg() && region != game::Region::Cn {
            for (i, p) in plan.players.iter().enumerate() {
                if arena::is_streamer_alias(&p.name) && p.account_id.is_none() {
                    plan.need_stats[i] = false;
                    plan.need_extras[i] = false;
                }
            }
        }
        refreshing = plan.need_stats.iter().chain(&plan.need_extras).filter(|n| **n).count();
        if refreshing > 0 {
            eprintln!("刷新缓存里的 {} 人，{:.1}s", plan.need_stats.iter().filter(|n| **n).count(), secs());
            start(&mut lookups, Arc::new(plan), true);
        }
    }

    // The full mode's clans and deep stats, asked for once every lookup has landed (they fill what it left out) and
    // again while some are missing; they arrive here beside the live feed. Ends with this function.
    let (full_tx, mut full_rx) = tokio::sync::oneshot::channel::<Option<fetch::FullFetch>>();
    let mut full_tx = (opts.mode == plan_a::Mode::Full).then_some(full_tx);
    let mut full_job = tokio::task::JoinSet::new();
    // ranked battles only, once everyone has been looked up; ends with this function
    let (ranked_tx, mut ranked_rx) = tokio::sync::oneshot::channel::<HashMap<String, fetch::ranked::Ranked>>();
    let mut ranked_tx = (arena.match_group.as_deref() == Some("ranked")).then_some(ranked_tx);
    let mut ranked_job = tokio::task::JoinSet::new();
    let plan_feed = plans.cloned().map(|p| (p, session.clone(), personal.then(|| data.to_path_buf())));
    // The guessed realm has no verified roster. Do not publish frames from a leftover stream.
    let mut feed = (!pending_vote).then(|| {
        if region == game::Region::Cn {
            LiveFeed::waiting_for_cn(&arena, &view, &models_dir(data), &expected_file, plan_feed)
        } else {
            let stream_path = game::live_replay(file);
            if has_aliases && region.is_wg() && !cw && !stream_path.exists() {
                LiveFeed::waiting_with_expected(&arena, &view, &models_dir(data), &expected_file, expected.clone(), plan_feed)
            } else {
                LiveFeed::open_with_expected(&arena, &view, &models_dir(data), Some(&stream_path), &expected_file, expected.clone(), plan_feed)
            }
        }
    }).and_then(|f| f.map_err(|e| eprintln!("这一局没有实况: {e:#}")).ok());
    if let Some(f) = feed.as_mut() {
        let start_utc = arena
            .date_time
            .as_deref()
            .and_then(|dt| crate::joint::parse_local_battle_time_utc(dt, None));
        f.enable_joint(crate::joint::JointConfig {
            region,
            start_utc,
            battle_meta_base: capture.data["battle_meta"].clone(),
            arena_vehicles: arena.vehicles.clone(),
        });
        if log.is_some() && record_to_disk {
            f.capture();
        }
    }
    // the closing stake of the feed once it is over (`close`)
    let mut tail: Option<String> = None;
    if let Some((feed, game)) = feed.as_mut().zip(radar_core::streamer::game_of(file)) {
        feed.streamer(radar_core::streamer::read(game));
    }
    let mut refetch = fetch::Refetch::default();
    let mut cn_retry = CnRosterRetry::default();
    let mut fetching = true; // something was on its way at the last look
    let mut clans_pending = false; // decoupled Update::Clan arrivals batched until lookups settle
    loop {
        let (mut dirty, mut rescore, mut round, was_refreshing) = (false, false, false, refreshing > 0);
        let (mut tables_changed, mut expected_changed, mut full_or_ranked_came, mut clans_flushed, mut full_filled) = (false, false, false, false, false);
        // a finished lookup leaves its set, after it has sent: an empty set has delivered (read just below) or failed
        while let Some(res) = lookups.try_join_next() {
            if let Err(e) = res {
                if !e.is_cancelled() {
                    eprintln!("战绩查询任务异常结束: {e}");
                }
            }
        }
        for jobs in [&mut ranked_job, &mut full_job, &mut table_jobs] {
            while jobs.try_join_next().is_some() {}
        }
        while let Ok(upd) = table_rx.try_recv() {
            match upd {
                TableUpdate::Ships(found) => {
                    if found.missing(&ids).len() < catalog.missing(&ids).len() {
                        catalog = found;
                        (dirty, rescore, tables_changed) = (true, true, true);
                        eprintln!("船表补上了，还缺 {} 条 | {:.1}s", catalog.missing(&ids).len(), secs());
                    }
                }
                TableUpdate::Expected(map) => {
                    if !map.is_empty() && !same_expected(&expected, &map) {
                        expected = map;
                        (dirty, rescore, tables_changed, expected_changed) = (true, true, true, true);
                        eprintln!("期望值表已更新 | {:.1}s", secs());
                    }
                }
            }
        }
        if expected_changed {
            session = seat::Session::from_history(log_dir, &data.join("history-results.json"), &expected, &view.date_time);
            for r in ranked.borrow_mut().values_mut() {
                r.rescore(&expected);
            }
        }
        if let Ok(mut found) = ranked_rx.try_recv() {
            for r in found.values_mut() {
                r.rescore(&expected);
            }
            eprintln!("排位数据到了，{} 人 | {:.1}s", found.len(), secs());
            *ranked.borrow_mut() = found;
            // the models read the ranked numbers from here on
            (dirty, rescore, full_or_ranked_came) = (true, true, true);
        }
        if let Ok(Some(full)) = full_rx.try_recv() {
            eprintln!("军团和深层战绩到了，补上 {} 人，缺 {} 项 | {:.1}s", full.filled.len(), full.missing, secs());
            full_filled = !full.filled.is_empty();
            for (i, update) in full.filled {
                players[i].apply(update);
                dirty_meta[i] = true;
            }
            if let Some(feed) = &mut feed {
                feed.full(full.inputs, full.missing);
            }
            (dirty, rescore, full_or_ranked_came) = (true, true, true);
        }
        if let Some(rx) = urgent_rx.as_mut() {
            match rx.try_recv() {
                Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {}
                got => {
                    urgent_rx = None;
                    let now_urgent = Instant::now();
                    for (i, age) in urgent.answer(got, &mut players, opts) {
                        dirty_stats[i] = true;
                        aged.push((i, age));
                        aged_at.insert(i, now_urgent);
                        (rescore, round) = (true, true);
                    }
                    dirty = true;
                }
            }
        }
        while let Ok((i, update, refresh)) = rx.try_recv() {
            if matches!(update, fetch::Update::Clan { .. }) {
                let applied = if refresh {
                    players[i].refresh(update)
                } else {
                    let before = players[i].clan.clone();
                    players[i].apply(update);
                    players[i].clan != before
                };
                if applied {
                    if refresh {
                        if cw {
                            if let Some(real) = players[i].wg_region() {
                                cache.refreshed(real, &players[i], opts, false);
                            }
                        } else {
                            let target = if region.is_wg() { players[i].wg_region().unwrap_or(region) } else { region };
                            cache.refreshed(target, &players[i], opts, false);
                        }
                    } else {
                        dirty_meta[i] = true;
                    }
                    dirty = true;
                    clans_pending = true;
                }
                continue;
            }
            let stats = matches!(update, fetch::Update::Stats(_));
            if refresh {
                refreshing -= 1;
                if !players[i].refresh(update) {
                    continue; // failed: the cached numbers stay
                }
                if cw {
                    if let Some(real) = players[i].wg_region() {
                        cache.refreshed(real, &players[i], opts, stats);
                    }
                } else {
                    let target = if region.is_wg() { players[i].wg_region().unwrap_or(region) } else { region };
                    cache.refreshed(target, &players[i], opts, stats);
                }
            } else {
                note(&update, secs(), &mut first_stats, &mut first_extras);
                if !urgent.land(&mut players, i, update, &mut aged) {
                    continue; // a late failure under what the urgent answer filled
                }
                if stats {
                    dirty_stats[i] = true;
                    aged_at.remove(&i);
                } else {
                    dirty_meta[i] = true;
                }
                round |= stats;
            }
            rescore |= stats;
            dirty = true;
        }
        // Batch decoupled clan arrivals into one rescore/cache/upload/log flush once lookups settle (prevents tripping
        // relay `/v1/upload` burst limits and redundant disk rewrites on every individual clan arrival).
        if clans_pending && lookups.is_empty() {
            clans_pending = false;
            (rescore, clans_flushed) = (true, true);
        }
        if rescore {
            let view = render(&players, &win, &catalog, &expected);
            let (updated, branch) = predict(&view, &session);
            win = updated;
            seats = seats_of(&view, &session);
            if !capture.data.is_null() {
                let before = state.lock().unwrap().live.len();
                let second = feed.as_ref().and_then(LiveFeed::second);
                if tables_changed {
                    capture.table_change(&catalog, &expected, second, before);
                }
                capture.snapshot(&seats, capture::history(&players, &arena, &catalog), win.margin, second, before, branch);
            }
            // the live estimate starts from the same numbers; the lines already given stay as they were
            if let Some(feed) = &mut feed {
                if expected_changed {
                    feed.replace_expected(expected.clone(), session.clone());
                }
                feed.update(&for_models(&view));
            }
            eprintln!("新战绩到货 | 还缺 {} 人，赛前 {win:?}，{:.1}s", failed(&players), secs());
        } else if dirty && !capture.data.is_null() {
            // Extras (including recent / deep) can arrive without a model update.
            let before = state.lock().unwrap().live.len();
            capture.snapshot(&seats, capture::history(&players, &arena, &catalog), None, feed.as_ref().and_then(LiveFeed::second), before, "stats_only");
        }
        let asked = std::mem::take(&mut state.lock().unwrap().refresh);
        let recovered = if region == game::Region::Cn {
            cn_retry.recover(&arena, data, file, feed.as_mut(), &players, opts, asked)
        } else if cw {
            cn_retry.recover_wg_clan(&arena, data, file, &players, opts, asked)
        } else if region.is_wg() && has_aliases {
            cn_retry.recover_wg_aliases(&arena, data, file, region, feed.as_mut(), &players, opts, asked)
        } else {
            None
        };
        let reason = if asked {
            "手动刷新"
        } else if recovered.is_some() {
            if cw { "军团战名单补查" } else if region == game::Region::Cn { "国服名单补查" } else { "主播模式名单补查" }
        } else {
            "自动重试"
        };
        if let Some(plan) = recovered.or_else(|| refetch.next(&players, opts, asked, Instant::now())) {
            eprintln!("{reason} | {} 人，{:.1}s", plan.need_stats.iter().filter(|n| **n).count(), secs());
            players = plan.players.clone();
            start(&mut lookups, Arc::new(plan), false);
            (dirty, fetching) = (true, true);
            let mut st = state.lock().unwrap();
            st.fetching = true;
            if !cw && cw::has_foreign_wg(&players, region) {
                st.region = None;
            }
        }
        if dirty {
            let mut view = render(&players, &win, &catalog, &expected);
            // the win rates exist: rows being asked for again must not send the whole panel back to waiting
            view.pending.retain(|what| what != "stats");
            battle = publish(&view)?;
        }
        // a round's stats, the refresh, the ranked numbers or the full mode's, or everything asked for, have landed: the
        // cache, and the log's first line as the battle now stands (not before the rows the urgent answer filled are in)
        let complete = fetching && urgent.lookups_over(&players) && players.iter().all(|p| p.pending.is_empty());
        let stats_settled = urgent.lookups_over(&players) && refreshing == 0;
        let rows_settled = stats_settled && players.iter().all(|p| p.pending.is_empty());
        let clans_settled = lookups.is_empty();
        let refreshed = was_refreshing && refreshing == 0;
        let cache_event = complete || refreshed || clans_flushed || full_filled || tables_changed || round && urgent.lookups_over(&players);
        let ready_to_upload = relay_slots.iter().any(|s| {
            (s.ticket.is_some() || s.late.as_ref().is_some_and(|j| j.is_finished()))
                && s.sink.as_ref().is_some_and(|sk| {
                    let g = sk.lock().unwrap();
                    !g.stats.is_empty() || !g.deltas.is_empty() || (clans_settled && !g.clans.is_empty())
                })
        });
        if cache_event {
            keep(&mut cache, &players, &mut dirty_stats, &mut dirty_meta, &mut aged, &mut aged_at, complete || !fetching).await;
            send_up_all(stats_relay, &mut relay_slots, clans_settled).await;
        } else if ready_to_upload {
            send_up_all(stats_relay, &mut relay_slots, clans_settled).await;
        }
        if cache_event || tables_changed || full_or_ranked_came {
            if let Some(path) = &log_file {
                let live = live_lines(state, &tail);
                match check_log_dir(data, path).and_then(|()| write_log(path, &battle, &seats, &live, &capture.data)) {
                    Ok(file) => log = Some(file),
                    Err(e) => eprintln!("留底没更新: {e:#}"),
                }
            }
        }
        if refreshed {
            eprintln!("缓存刷新完 | {:.1}s", secs());
        }
        // shortcut: one roster snapshot misses late recoveries, revisit with the minute-5 fallback policy.
        if let Some(tx) = full_tx.take_if(|_| rows_settled && clans_settled) {
            let (clients, players, file, relay) = (clients.clone(), players.clone(), data.join("clans.json"), relay.cloned());
            full_job.spawn(async move { drop(tx.send(full_inputs(&clients, region, &players, opts, file, &fetch::FULL_TRIES, relay).await)) });
        }
        if let Some(tx) = ranked_tx.take_if(|_| stats_settled) {
            let asked: Vec<(String, String)> = players.iter().zip(&arena.vehicles).filter_map(|(p, v)| Some((p.account_id.clone()?, v.ship_id.clone()))).collect();
            let (clients, expected) = (clients.clone(), expected.clone());
            ranked_job.spawn(async move { drop(tx.send(fetch::ranked::fetch_ranked(&clients, region, &asked, &expected).await)) });
        }
        if !fetching && refreshing == 0 && lookups.is_empty() {
            state.lock().unwrap().fetching = false; // nothing more goes into the player cache from here
        }
        if complete {
            fetching = false;
            let vs = clients.vortex.stats();
            eprintln!(
                "全部拉完 | 第一个人品或七天 {:.1}s，{:.1}s | vortex 主 {} 备 {} 重试 {} 峰值 {}",
                first_extras.unwrap_or_default(),
                secs(),
                vs.primary,
                vs.backup,
                vs.retries,
                vs.peak,
            );
        }
        // Flush once, before the settler can append. Keep the original stake and log on a failed rewrite.
        let mut finish = |f: Option<LiveFeed>, log: &mut Option<std::fs::File>, tail: &mut Option<String>, interrupted: bool| {
            let Some(mut f) = f else { return };
            let joint_changed = if interrupted {
                f.abort_joint("stream_interrupted")
            } else {
                f.finish_joint()
            };
            if joint_changed {
                if let Some(j) = f.joint_display() {
                    state.lock().unwrap().joint = j.clone();
                }
            }
            if !interrupted {
                close(&mut f, log, tail);
            }
            if let Some((path, open)) = log_file.as_ref().zip(log.as_ref()).filter(|_| record_to_disk && !capture.data.is_null()) {
                capture.finish(&mut f, &catalog, interrupted);
                match check_log_dir(data, path).and_then(|()| finish_log(path, open, &capture.data)) {
                    Ok(file) => *log = Some(file),
                    Err(e) => eprintln!("采集数据没写进留底: {e:#}"),
                }
            }
        };
        // A continuous stream can keep producing lines through a change of battle. Check before publishing.
        let check_first = region == game::Region::Cn || region_source == RegionSource::Guessed;
        let advance = check_first && next_battle();
        let poll = if advance { None } else {
            feed.as_mut().map(|f| {
                if !f.attached() { Ok(Poll::Idle) } else { f.poll() }
            })
        };
        match poll {
            Some(Ok(Poll::Line(line))) => {
                let frame = serde_json::from_value(line["live"].clone()).ok();
                let line_str = line.to_string();
                if let Some(file) = log.as_mut() {
                    if let Err(e) = writeln!(file, "{line_str}") {
                        eprintln!("留底没写进去: {e}");
                        log = None;
                    }
                }
                let joint_changed = feed
                    .as_mut()
                    .is_some_and(|f| f.advance_joint(&line, &catalog, &capture, &view));
                let joint_next = joint_changed
                    .then(|| feed.as_ref().and_then(LiveFeed::joint_display).cloned())
                    .flatten();
                let mut state = state.lock().unwrap();
                state.live.push(line_str);
                if frame.is_some() {
                    state.frames.extend(frame);
                    state.frames_gen = state.frames_gen.wrapping_add(1);
                }
                if let Some(j) = joint_next {
                    state.joint = j;
                }
            }
            Some(Ok(Poll::Ended)) => {
                finish(feed.take(), &mut log, &mut tail, false);
            }
            Some(Err(e)) => {
                eprintln!("实况中断: {e:#}");
                finish(feed.take(), &mut log, &mut tail, true);
            }
            // A renamed replay can stay open at EOF forever without being truncated.
            Some(Ok(Poll::Idle)) | None if advance || (!check_first && next_battle()) => {
                finish(feed.take(), &mut log, &mut tail, false);
                if urgent.release(&mut players) {
                    let mut view = render(&players, &win, &catalog, &expected);
                    view.pending.retain(|what| what != "stats");
                    battle = publish(&view)?;
                    if let Some(path) = &log_file {
                        let live = live_lines(state, &tail);
                        if let Err(e) = check_log_dir(data, path).and_then(|()| write_log(path, &battle, &seats, &live, &capture.data)) {
                            eprintln!("留底没更新: {e:#}");
                        }
                    }
                }
                if fetching || refreshing > 0 || !lookups.is_empty() || clans_pending || dirty_stats.iter().any(|&d| d) || dirty_meta.iter().any(|&d| d) {
                    keep(&mut cache, &players, &mut dirty_stats, &mut dirty_meta, &mut aged, &mut aged_at, !fetching).await;
                    if let Some(path) = &log_file {
                        let live = live_lines(state, &tail);
                        if let Err(e) = check_log_dir(data, path).and_then(|()| write_log(path, &battle, &seats, &live, &capture.data)) {
                            eprintln!("留底没更新: {e:#}");
                        }
                    }
                }
                send_up_all(stats_relay, &mut relay_slots, true).await;
                return Ok(region);
            }
            Some(Ok(Poll::Idle)) if region == game::Region::Cn && !file.is_file() => {
                // The game can rename the stream in place: the old handle then sits at EOF forever.
                finish(feed.take(), &mut log, &mut tail, false);
                settle.poll();
            }
            Some(Ok(Poll::Idle)) => {}
            // without a feed: once the ranked numbers, the full mode's and the background table tasks are in the log too
            None if !pending_vote && !fetching && refreshing == 0 && lookups.is_empty() && failed(&players) == 0 && full_tx.is_none() && ranked_tx.is_none() && ranked_job.is_empty() && full_job.is_empty() && table_jobs.is_empty() => {
                send_up_all(stats_relay, &mut relay_slots, true).await;
                return Ok(region);
            }
            None => settle.poll(),
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// The battle's feed is over: its closing stake goes into the log after the last frame, and is kept for the log's
/// rewrites (`tail`), not with the frames the windows are shown.
fn close(feed: &mut LiveFeed, log: &mut Option<std::fs::File>, tail: &mut Option<String>) {
    if let Some(line) = feed.close() {
        if let Some(file) = log.as_mut() {
            if let Err(e) = writeln!(file, "{line}") {
                eprintln!("留底没写进去: {e}");
                *log = None;
            }
        }
        *tail = Some(line);
    }
}

fn check_log_dir(data: &Path, log_file: &Path) -> Result<()> {
    let Some(dir) = log_file.parent().filter(|d| !d.as_os_str().is_empty()) else { return Ok(()) };
    let inside = dir.starts_with(data) && dir != data;
    if inside {
        anyhow::ensure!(radar_core::own::under(data, dir), "{} 不是本程序自己的目录", dir.display());
    }
    std::fs::create_dir_all(dir)?;
    if inside {
        anyhow::ensure!(radar_core::own::dir(dir), "{} 不是本程序自己的目录", dir.display());
    }
    Ok(())
}

/// Where the log of this battle goes: into the history for one that is recorded (`arena::recorded`), else a scratch
/// file outside it that the next such battle writes over (the live view reads what `serve` holds, not this file). An
fn log_path(log_dir: &Path, arena: &arena::Arena, date_time: &str, uploading: bool) -> std::path::PathBuf {
    if arena.recorded() {
        log_dir.join(format!("{}.jsonl", replay_stamp(date_time)))
    } else if uploading && arena::operation(arena.match_group.as_deref()) {
        log_dir.with_file_name(history::OPS_LOGS).join(format!("{}.jsonl", replay_stamp(date_time)))
    } else {
        std::env::temp_dir().join("potato-radar-unrecorded.jsonl")
    }
}

/// The roster as the models read it: in a ranked battle the ranked numbers on the random scale (`fetch::ranked::for_models`).
fn for_models(view: &battle::BattleView) -> battle::BattleView {
    let mut view = view.clone();
    view.allies.players.iter_mut().chain(&mut view.enemies.players).for_each(fetch::ranked::for_models);
    view
}

/// It reads no clan or deep stats (those of the full mode are for minute 5), and the seats have no roster yet, so
/// everyone counts as solo. `personal` = the data folder when 设置 ticks 「个人修正」.
#[cfg(test)]
fn forecast(plan_a: Option<plan_a::Mode>, view: &battle::BattleView, map: &str, session: &seat::Session, personal: Option<&Path>) -> win::WinProbability {
    prediction(plan_a, view, map, session, personal).0
}

pub(crate) fn prediction(plan_a: Option<plan_a::Mode>, view: &battle::BattleView, map: &str, session: &seat::Session, personal: Option<&Path>) -> (win::WinProbability, &'static str) {
    if win::clan(view) || view.allies.players.is_empty() || view.enemies.players.is_empty() {
        return (win::WinProbability::default(), "not_applicable");
    }
    let mut win = win::predict(view, map);
    win.margin = win.margin.filter(|p| p.is_finite());
    if let Some(mode) = plan_a {
        let me = view.allies.players.iter().find(|p| p.is_self).and_then(|p| p.account_id.as_deref()?.parse::<i64>().ok()).filter(|a| *a > 0);
        let adapters = personal.zip(me).map(|(data, me)| plan_a::personal::load(&plan_a::personal::file(data, me), mode.hyper()));
        if let Some(p) = plan_a::forecast(mode, view, session, adapters) {
            win.margin = p.is_finite().then_some(p);
            return (win, mode.arg());
        }
    }
    (win, if plan_a.is_some() { "legacy_fallback" } else { "legacy" })
}

/// Drops objects inside a live frame whose numeric fields became `null` from a non-finite model output (e.g. a 1v0
pub(crate) fn sanitize_live(line: &mut serde_json::Value) {
    let Some(live) = line.get_mut("live").and_then(serde_json::Value::as_object_mut) else { return };
    let bad_obj = |v: &serde_json::Value, keys: &[&str]| v.is_object() && keys.iter().any(|k| !v[k].is_number());
    if live.get("own").is_some_and(|v| bad_obj(v, &["with", "without", "target", "even"])) {
        live.insert("own".into(), serde_json::Value::Null);
    }
    if live.get("risk").is_some_and(|v| bad_obj(v, &["ours", "theirs", "after"])) {
        live.insert("risk".into(), serde_json::Value::Null);
    }
    if let Some(weights) = live.get_mut("ship_weights").and_then(serde_json::Value::as_array_mut) {
        weights.retain(|w| w["dp"].is_number() && w["per_bar"].is_number());
    }
}

/// A growing file can keep an old timestamp. Only a complete, verified CN roster may override this hint.
const ROSTER_STALE_GAP: Duration = Duration::from_secs(2);

fn replay_is_fresh(arena: SystemTime, replay: SystemTime) -> bool {
    !matches!(arena.duration_since(replay), Ok(age) if age > ROSTER_STALE_GAP)
}

/// Keeps only human ids belonging to human players in `vehicles` (bot entries of this battle's seats stay), and discards
/// the whole map when fewer than half of the decoded human ids belong to this battle's humans (e.g. a stale replay
/// sharing only the player's own nickname). Bot entries are not counted: a battle full of bots is not a stale roster.
fn filter_battle_roster(vehicles: &[arena::Vehicle], mut accounts: HashMap<String, Roster>) -> HashMap<String, Roster> {
    let total = human_ids(&accounts);
    let seats: HashSet<&str> = vehicles.iter().map(|v| v.name.as_str()).collect();
    let humans: HashSet<&str> = vehicles.iter().filter(|v| !arena::is_bot_name(&v.name)).map(|v| v.name.as_str()).collect();
    accounts.retain(|name, e| if e.human.is_some() { humans.contains(name.as_str()) } else { seats.contains(name.as_str()) });
    if human_ids(&accounts) * 2 < total {
        accounts.clear();
    }
    accounts
}

type Roster = live::replay::RosterAccount;

fn human_ids(accounts: &HashMap<String, Roster>) -> usize {
    accounts.values().filter(|e| e.human.is_some()).count()
}

/// Waits for the battle's lookup until `deadline`, or until `asked_at + HEARD_MS` once `heard` says the server has the
/// list in hand; None when it did not come in time (the job goes on, for its late ticket).
#[cfg(test)]
async fn wait_for_cache<T>(job: &mut tokio::task::JoinHandle<T>, heard: &mut tokio::sync::oneshot::Receiver<()>, asked_at: tokio::time::Instant, mut deadline: tokio::time::Instant) -> Option<Result<T, tokio::task::JoinError>> {
    let mut listening = true;
    loop {
        tokio::select! {
            got = &mut *job => return Some(got),
            said = &mut *heard, if listening => {
                listening = false;
                if said.is_ok() {
                    deadline = deadline.max(asked_at + Duration::from_millis(relay::HEARD_MS));
                }
            }
            () = tokio::time::sleep_until(deadline) => return None,
        }
    }
}

/// Drops human ids that do not map to `region` (a bot entry of the same name stays); returns how many were dropped.
fn keep_realm_accounts(region: game::Region, accounts: &mut HashMap<String, Roster>) -> usize {
    let mut dropped = 0;
    for e in accounts.values_mut() {
        if e.human.is_some_and(|id| game::Region::from_account(id) != Some(region)) {
            e.human = None;
            dropped += 1;
        }
    }
    accounts.retain(|_, e| e.human.is_some() || e.has_bot);
    dropped
}

/// Keeps all WG human ids (Asia/EU/NA) when the roster is anchored to `region` (either the user's own seat belongs to
/// `region`, or when `me` is absent in a partial early packet, at least one matched human belongs to `region`).
/// Unanchored rosters fall back to `keep_realm_accounts`, preserving stale-replay rejection (`u18-9`).
fn keep_wg_battle_accounts(region: game::Region, vehicles: &[arena::Vehicle], accounts: &mut HashMap<String, Roster>) -> usize {
    let me_ok = vehicles
        .iter()
        .find(|v| v.relation == 0)
        .and_then(|v| accounts.get(&v.name))
        .and_then(|e| e.human)
        .is_none_or(|id| game::Region::from_account(id).is_some_and(game::Region::is_wg));
    let own_in_region = vehicles
        .iter()
        .filter(|v| matches!(v.relation, 0 | 1) && !arena::is_bot_name(&v.name))
        .filter_map(|v| accounts.get(&v.name)?.human)
        .any(|id| game::Region::from_account(id) == Some(region));
    if !me_ok || !own_in_region {
        return keep_realm_accounts(region, accounts);
    }
    let mut dropped = 0;
    for e in accounts.values_mut() {
        if e.human.is_some_and(|id| !game::Region::from_account(id).is_some_and(game::Region::is_wg)) {
            e.human = None;
            dropped += 1;
        }
    }
    accounts.retain(|_, e| e.human.is_some() || e.has_bot);
    dropped
}

fn own_side_voters(vehicles: &[arena::Vehicle], accounts: &HashMap<String, Roster>) -> usize {
    let own: HashSet<&str> = vehicles
        .iter()
        .filter(|v| matches!(v.relation, 0 | 1) && !arena::is_bot_name(&v.name))
        .map(|v| v.name.as_str())
        .collect();
    accounts.iter().filter(|(name, e)| own.contains(name.as_str()) && e.human.and_then(game::Region::from_account).is_some()).count()
}

/// Resolves the battle's region from the roster's account ids: only when `source` is `Guessed` may a strict majority
/// (> half of at least 2 matched own-side human voters with positive ids) override `passed`.
fn region_from_roster(passed: game::Region, source: RegionSource, vehicles: &[arena::Vehicle], accounts: &HashMap<String, Roster>) -> game::Region {
    if source != RegionSource::Guessed {
        return passed;
    }
    let voters: HashSet<&str> = vehicles
        .iter()
        .filter(|v| matches!(v.relation, 0 | 1) && !arena::is_bot_name(&v.name))
        .map(|v| v.name.as_str())
        .collect();
    let mut counts: HashMap<game::Region, usize> = HashMap::new();
    let mut total = 0usize;
    for (name, e) in accounts {
        if !voters.contains(name.as_str()) {
            continue;
        }
        if let Some(r) = e.human.and_then(game::Region::from_account) {
            *counts.entry(r).or_default() += 1;
            total += 1;
        }
    }
    if total < 2 {
        return passed;
    }
    counts.into_iter().max_by_key(|&(_, n)| n).filter(|&(_, n)| n * 2 > total).map_or(passed, |(r, _)| r)
}

fn resolve_roster(passed: game::Region, source: RegionSource, vehicles: &[arena::Vehicle], raw_accounts: HashMap<String, Roster>) -> (game::Region, HashMap<String, Roster>, usize) {
    let mut accounts = filter_battle_roster(vehicles, raw_accounts);
    let region = region_from_roster(passed, source, vehicles, &accounts);
    let dropped = keep_realm_accounts(region, &mut accounts);
    (region, accounts, dropped)
}

fn needs_vote(region_source: RegionSource, region: game::Region, arena: &arena::Arena, accounts: &HashMap<String, Roster>) -> bool {
    region_source == RegionSource::Guessed && (region != game::Region::Cn || arena.clan()) && !arena.lesta()
        && own_side_humans(arena) >= 2 && own_side_voters(&arena.vehicles, accounts) < 2
}

fn resolve_battle_roster(passed: game::Region, source: RegionSource, arena: &arena::Arena, raw_accounts: HashMap<String, Roster>) -> (game::Region, HashMap<String, Roster>, usize) {
    if !arena.clan() || arena.lesta() {
        let mut accounts = filter_battle_roster(&arena.vehicles, raw_accounts);
        let region = region_from_roster(passed, source, &arena.vehicles, &accounts);
        let dropped = if !arena.lesta() && region.is_wg() {
            keep_wg_battle_accounts(region, &arena.vehicles, &mut accounts)
        } else {
            keep_realm_accounts(region, &mut accounts)
        };
        return (region, accounts, dropped);
    }
    // Only verified full rosters reach this path. The battle's own side still votes for the home realm.
    let region = region_from_roster(passed, source, &arena.vehicles, &raw_accounts);
    if region == game::Region::Cn {
        return resolve_roster(passed, source, &arena.vehicles, raw_accounts);
    }
    // A CN roster can be present when switching clients, but cannot supply IDs to a WG plan.
    let mut accounts = raw_accounts;
    let before = human_ids(&accounts);
    accounts.retain(|_, entry| entry.human.is_none_or(|id| game::Region::from_account(id).is_some_and(game::Region::is_wg)));
    let dropped = before - human_ids(&accounts);
    (region, accounts, dropped)
}

fn initial_roster_wait(region: game::Region, source: RegionSource) -> RosterWait {
    if region == game::Region::Cn {
        RosterWait::Complete
    } else if source == RegionSource::Guessed {
        RosterWait::Vote
    } else {
        RosterWait::None
    }
}

fn own_side_humans(arena: &arena::Arena) -> usize {
    arena.vehicles.iter().filter(|v| matches!(v.relation, 0 | 1) && !arena.bot_vehicle(v)).count()
}

fn roster_wait_done(wait: RosterWait, arena: &arena::Arena, accounts: &HashMap<String, Roster>) -> bool {
    match wait {
        RosterWait::None => true,
        RosterWait::Vote => own_side_humans(arena) < 2 || roster_ready(arena, accounts) || own_side_voters(&arena.vehicles, accounts) >= 2,
        RosterWait::Complete => roster_ready(arena, accounts),
        RosterWait::Aliases => alias_roster_ready(arena, accounts),
    }
}

fn alias_roster_ready(arena: &arena::Arena, ids: &HashMap<String, live::replay::RosterAccount>) -> bool {
    arena
        .vehicles
        .iter()
        .filter(|v| arena::is_streamer_alias(&v.name))
        .all(|v| {
            if v.relation == 0 {
                ids.get(&v.name).is_some_and(|e| e.human.is_some() && !e.has_bot)
            } else {
                ids.get(&v.name).is_some_and(|e| e.human.is_some() != e.has_bot)
            }
        })
}

fn suppress_unresolved_aliases(
    plan: &mut fetch::Plan,
    region: game::Region,
    refresh: bool,
    tx: &UnboundedSender<(usize, fetch::Update, bool)>,
) {
    if region == game::Region::Cn || !region.is_wg() {
        return;
    }
    for (i, p) in plan.players.iter().enumerate() {
        if arena::is_streamer_alias(&p.name) && p.account_id.is_none() {
            if !refresh {
                if plan.need_stats[i] {
                    let mut row = fetch::RawPlayer::new(&p.name);
                    row.ships = p.ships.clone();
                    row.evidence = p.evidence.clone();
                    drop(tx.send((i, fetch::Update::Stats(row), false)));
                }
                if plan.need_extras[i] {
                    drop(tx.send((i, fetch::Update::Extras(None, None), false)));
                }
            }
            plan.need_stats[i] = false;
            plan.need_extras[i] = false;
        }
    }
}

/// How long a China server battle waits for the roster in temp.wowsreplay: its vortex finds nobody by name.
const CN_ROSTER_WAIT: Duration = Duration::from_secs(20);

struct VerifiedCn {
    ids: HashMap<String, Roster>,
    file: std::fs::File,
}

pub(crate) fn late_vote(arena: &arena::Arena, data: &Path, file: &Path, fallback: game::Region) -> Option<game::Region> {
    let modified = file.metadata().ok()?.modified().ok()?;
    let version = arena.client_version_from_xml.as_deref()?;
    let defs = live::Defs::load_cached(&models_dir(data).join("defs"), version).ok()?;
    let ids = roster_snapshot(arena, data, file, RosterWait::Vote, Some(modified), version, &defs, &mut ReplayTail::new());
    (own_side_voters(&arena.vehicles, &ids) >= 2).then(|| region_from_roster(fallback, RegionSource::Guessed, &arena.vehicles, &ids))
}

pub(crate) fn checked_cn_ids(arena: &arena::Arena, data: &Path, path: &Path) -> Option<HashMap<String, Roster>> {
    checked_cn_file(arena, data, path).map(|v| v.ids)
}

pub(crate) fn checked_wg_clan_ids(arena: &arena::Arena, data: &Path, path: &Path) -> Option<HashMap<String, Roster>> {
    checked_wg_clan_file(arena, data, path).map(|v| v.ids)
}

/// Verify the very handle the feed will follow, not a path that can be replaced between opens.
fn checked_cn_file(arena: &arena::Arena, data: &Path, path: &Path) -> Option<VerifiedCn> {
    checked_cn_after(arena, data, path, 0)
}

fn checked_cn_after(arena: &arena::Arena, data: &Path, path: &Path, offset: u64) -> Option<VerifiedCn> {
    checked_stream_after(arena, data, path, offset, live::replay::matched_cn_accounts_shared)
}

fn checked_wg_clan_file(arena: &arena::Arena, data: &Path, path: &Path) -> Option<VerifiedCn> {
    checked_stream_after(arena, data, path, 0, live::replay::matched_wg_clan_accounts_shared)
}

fn checked_stream_after(
    arena: &arena::Arena,
    data: &Path,
    path: &Path,
    offset: u64,
    verify: fn(Arc<live::Defs>, &[u8], &arena::Arena) -> Option<HashMap<String, Roster>>,
) -> Option<VerifiedCn> {
    use std::io::Read;
    let defs = live::Defs::load_cached(&models_dir(data).join("defs"), arena.client_version_from_xml.as_deref()?).ok()?;
    let mut bytes = Vec::new();
    game::wg_streams(path).find_map(|candidate| {
        let mut file = std::fs::File::open(candidate).ok()?;
        if file.metadata().ok()?.len() <= offset { return None; }
        bytes.clear();
        (&mut file).take(1 << 20).read_to_end(&mut bytes).ok()?;
        if bytes.is_empty() { return None; }
        let ids = verify(Arc::clone(&defs), &bytes, arena)?;
        Some(VerifiedCn { ids, file })
    })
}

#[derive(Default)]
struct CnRosterRetry {
    last_disk: Option<Instant>,
}

impl CnRosterRetry {
    fn recover(&mut self, arena: &arena::Arena, data: &Path, file: &Path, mut feed: Option<&mut LiveFeed>, players: &[fetch::RawPlayer], opts: fetch::Options, asked: bool) -> Option<fetch::Plan> {
        let need = players.iter().any(|p| p.status == fetch::Status::Unavailable && !p.waits("stats") && (asked || p.account_id.is_none()));
        let due = self.last_disk.is_none_or(|last| last.elapsed() >= Duration::from_secs(2));
        let scan_from = if asked || need || feed.as_ref().is_some_and(|f| !f.attached()) {
            Some(0)
        } else if due {
            feed.as_deref().and_then(LiveFeed::idle_offset)
        } else {
            None
        };
        let mut ids = None;
        if let Some(offset) = scan_from.filter(|_| asked || due) {
            self.last_disk = Some(Instant::now());
            if let Some(found) = checked_cn_after(arena, data, file, offset) {
                if let Some(f) = feed.as_deref_mut() {
                    if let Err(e) = f.follow_verified(found.file) {
                        eprintln!("国服录像暂时无法跟读: {e}");
                    }
                }
                ids = Some(found.ids);
            }
        }
        if !need { return None; }
        let ids = ids.or_else(|| feed.and_then(|f| f.cn_roster(arena)))?;
        fetch::Refetch::recovered(players, opts, &ids, asked)
    }

    fn recover_wg_clan(&mut self, arena: &arena::Arena, data: &Path, file: &Path, players: &[fetch::RawPlayer], opts: fetch::Options, asked: bool) -> Option<fetch::Plan> {
        let need = players.iter().any(|p| p.status == fetch::Status::Unavailable && !p.waits("stats") && (asked || p.account_id.is_none()));
        if !need {
            return None;
        }
        let due = asked || self.last_disk.is_none_or(|last| last.elapsed() >= Duration::from_secs(2));
        if !due {
            return None;
        }
        self.last_disk = Some(Instant::now());
        let ids = checked_wg_clan_ids(arena, data, file)?;
        fetch::Refetch::recovered(players, opts, &ids, asked)
    }

    #[allow(clippy::too_many_arguments)]
    fn recover_wg_aliases(
        &mut self,
        arena: &arena::Arena,
        data: &Path,
        file: &Path,
        region: game::Region,
        feed: Option<&mut LiveFeed>,
        players: &[fetch::RawPlayer],
        opts: fetch::Options,
        asked: bool,
    ) -> Option<fetch::Plan> {
        let need_stats = players.iter().any(|p| {
            arena::is_streamer_alias(&p.name)
                && p.status == fetch::Status::Unavailable
                && !p.waits("stats")
                && (asked || p.account_id.is_none())
        });
        let need_feed = feed.as_ref().is_some_and(|f| !f.attached())
            && arena.vehicles.iter().any(|v| arena::is_streamer_alias(&v.name));
        if !need_stats && !need_feed {
            return None;
        }
        let due = asked || self.last_disk.is_none_or(|last| last.elapsed() >= Duration::from_secs(2));
        if !due {
            return None;
        }
        self.last_disk = Some(Instant::now());
        let replay_path = game::live_replay(file);
        let mut opened = std::fs::File::open(&replay_path).ok()?;
        let arena_mtime = std::fs::metadata(file).and_then(|m| m.modified()).ok();
        let replay_mtime = opened.metadata().and_then(|m| m.modified()).ok();
        if !arena_mtime.zip(replay_mtime).is_none_or(|(a, r)| replay_is_fresh(a, r)) {
            return None;
        }
        use std::io::Read;
        let mut bytes = Vec::new();
        (&mut opened).take(1 << 20).read_to_end(&mut bytes).ok()?;
        if bytes.is_empty() {
            return None;
        }
        let version = arena.client_version_from_xml.as_deref()?;
        let defs = live::Defs::load_cached(&models_dir(data).join("defs"), version).ok()?;
        let decoded = live::replay::accounts_for_shared(defs, &bytes, &arena.vehicles);
        let mut ids = filter_battle_roster(&arena.vehicles, decoded);
        let _ = keep_wg_battle_accounts(region, &arena.vehicles, &mut ids);
        if let Some(f) = feed.filter(|f| !f.attached() && !ids.is_empty()) {
            let _ = f.follow_verified(opened);
        }
        if !need_stats {
            return None;
        }
        fetch::Refetch::recovered(players, opts, &ids, asked)
    }
}

fn roster_ready(arena: &arena::Arena, ids: &HashMap<String, live::replay::RosterAccount>) -> bool {
    ids.values().any(|e| e.human.is_some())
        && arena.vehicles.iter().filter(|v| !arena.bot_vehicle(v)).all(|v| {
            if v.relation == 0 {
                ids.get(&v.name).is_some_and(|e| e.human.is_some())
            } else {
                ids.contains_key(&v.name)
            }
        })
}

/// Account ids by name from the roster the game has written to this battle's temp.wowsreplay. On the China server it is
/// waited for until everyone is in it (`CN_ROSTER_WAIT` at most); elsewhere what is there is taken, the rest are searched
/// for by name.
async fn roster_ids(arena: &arena::Arena, data: &Path, file: &Path, region: game::Region) -> HashMap<String, Roster> {
    roster_ids_wait(arena, data, file, if region == game::Region::Cn { RosterWait::Complete } else { RosterWait::None }).await
}

struct ReplayTail {
    buf: Vec<u8>,
    /// Raw leading bytes (before Lesta renumbering) used to detect file replacement even when `len > pos`.
    head: Vec<u8>,
    pos: u64,
    lesta_pos: usize,
    mtime: Option<SystemTime>,
    created: Option<SystemTime>,
    ids: HashMap<String, Roster>,
}

impl ReplayTail {
    const MAX_BYTES: usize = 16 << 20;
    const PREFIX_LEN: usize = 64;

    fn new() -> Self {
        Self { buf: Vec::new(), head: Vec::new(), pos: 0, lesta_pos: 0, mtime: None, created: None, ids: HashMap::new() }
    }

    fn reset(&mut self) {
        self.buf.clear();
        self.head.clear();
        self.pos = 0;
        self.lesta_pos = 0;
        self.mtime = None;
        self.created = None;
        self.ids.clear();
    }

    /// Incrementally reads newly appended bytes from `replay_path`, resetting cleanly on truncation or replacement.
    /// Returns `true` if bytes changed (or initial read occurred).
    fn refresh(&mut self, replay_path: &Path, lesta: bool) -> bool {
        use std::io::{Read, Seek, SeekFrom};
        let Ok(mut f) = std::fs::File::open(replay_path) else {
            let had = !self.buf.is_empty() || !self.ids.is_empty();
            self.reset();
            return had;
        };
        let Ok(meta) = f.metadata() else { return false };
        let len = meta.len();
        let mtime = meta.modified().ok();
        let created = meta.created().ok();
        let created_changed = self.created.zip(created).is_some_and(|(a, b)| a != b);
        let mut replaced = len < self.pos || (len == self.pos && mtime != self.mtime) || created_changed;
        if !replaced && !self.head.is_empty() {
            let mut probe = [0u8; Self::PREFIX_LEN];
            match f.read_exact(&mut probe[..self.head.len()]) {
                Ok(()) => replaced = probe[..self.head.len()] != self.head[..],
                Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => replaced = true,
                Err(_) => return false,
            }
        }
        if !replaced && len == self.pos && mtime == self.mtime {
            return false;
        }
        if replaced {
            self.reset();
        }
        if self.buf.len() >= Self::MAX_BYTES {
            self.mtime = mtime;
            self.created = created;
            return false;
        }
        if f.seek(SeekFrom::Start(self.pos)).is_err() {
            return false;
        }
        let old_len = self.buf.len();
        let room = Self::MAX_BYTES - old_len;
        if (&mut f).take(room as u64).read_to_end(&mut self.buf).is_err() {
            self.buf.truncate(old_len);
            return false;
        }
        if self.head.len() < Self::PREFIX_LEN {
            let need = (Self::PREFIX_LEN - self.head.len()).min(self.buf.len() - old_len);
            self.head.extend_from_slice(&self.buf[old_len..old_len + need]);
        }
        if lesta {
            // Only renumber complete packets and advance `lesta_pos` on packet boundaries so split
            // packets are never renumbered from a mid-packet offset or renumbered twice.
            while self.lesta_pos + 12 <= self.buf.len() {
                let size = u32::from_le_bytes(self.buf[self.lesta_pos..self.lesta_pos + 4].try_into().unwrap()) as usize;
                let Some(end) = self.lesta_pos.checked_add(12).and_then(|p| p.checked_add(size)) else {
                    break;
                };
                if end > self.buf.len() {
                    break;
                }
                let kind = live::lesta::renumber(u32::from_le_bytes(self.buf[self.lesta_pos + 4..self.lesta_pos + 8].try_into().unwrap()));
                self.buf[self.lesta_pos + 4..self.lesta_pos + 8].copy_from_slice(&kind.to_le_bytes());
                self.lesta_pos = end;
            }
        }
        self.pos = self.buf.len() as u64;
        self.mtime = mtime;
        self.created = created;
        replaced || self.buf.len() != old_len
    }
}

async fn roster_ids_wait(arena: &arena::Arena, data: &Path, file: &Path, wait: RosterWait) -> HashMap<String, Roster> {
    let Some(version) = arena.client_version_from_xml.as_deref() else { return HashMap::new() };
    // Resolve once outside the 500ms loop (previously re-parsed Defs JSON up to 40 times).
    let Ok(defs) = live::Defs::load_cached(&models_dir(data).join("defs"), version) else { return HashMap::new() };
    let arena_mtime = std::fs::metadata(file).and_then(|m| m.modified()).ok();
    let until = Instant::now() + if wait == RosterWait::None { Duration::ZERO } else { CN_ROSTER_WAIT };
    let mut tail = ReplayTail::new();
    loop {
        let ids = roster_snapshot(arena, data, file, wait, arena_mtime, version, &defs, &mut tail);
        if roster_wait_done(wait, arena, &ids) || Instant::now() >= until {
            return ids;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

#[allow(clippy::too_many_arguments)]
fn roster_snapshot(arena: &arena::Arena, data: &Path, file: &Path, wait: RosterWait, arena_mtime: Option<SystemTime>, version: &str, defs: &Arc<live::Defs>, tail: &mut ReplayTail) -> HashMap<String, Roster> {
    let replay_path = game::live_replay(file);
    let replay_mtime = std::fs::metadata(&replay_path).and_then(|m| m.modified()).ok();
    let fresh = arena_mtime.zip(replay_mtime).is_none_or(|(a, r)| replay_is_fresh(a, r));
    let strict_cw = arena.clan() && !arena.lesta() && wait != RosterWait::None;
    let mut ids = if fresh && ((wait != RosterWait::Complete && !strict_cw) || arena.lesta()) {
        if tail.refresh(&replay_path, live::lesta::is_client(version)) {
            let decoded = if tail.buf.is_empty() {
                HashMap::new()
            } else if wait == RosterWait::Vote && !arena.lesta() {
                live::replay::voted_accounts_shared(Arc::clone(defs), &tail.buf, arena)
            } else {
                live::replay::accounts_for_shared(Arc::clone(defs), &tail.buf, &arena.vehicles)
            };
            tail.ids = filter_battle_roster(&arena.vehicles, decoded);
        }
        tail.ids.clone()
    } else {
        HashMap::new()
    };
    if ids.is_empty() && wait != RosterWait::None && !arena.lesta() {
        if let Some(found) = checked_cn_file(arena, data, file) {
            if !fresh { eprintln!("国服录像时间偏早，本局席位、船和阵营核对通过"); }
            ids = found.ids;
        } else if arena.clan() {
            if let Some(found) = checked_wg_clan_file(arena, data, file) {
                if !fresh { eprintln!("军团战录像时间偏早，本局席位、船和阵营核对通过"); }
                ids = found.ids;
            }
        }
    }
    ids
}

/// `fetch::fetch_full_inputs` with the clan cache in `file`, whose disk I/O leaves the runtime's other work running.
pub(crate) async fn full_inputs(clients: &fetch::Clients, region: game::Region, players: &[fetch::RawPlayer], opts: fetch::Options, file: std::path::PathBuf, tries: &[Duration], relay: Option<Arc<Relay>>) -> Option<fetch::FullFetch> {
    let mut clans = tokio::task::block_in_place(|| cache::ClanCache::load(Some(file)));
    if let Some(r) = relay.filter(|_| opts.mode == plan_a::Mode::Full) {
        let mut by_region: Vec<(game::Region, std::collections::BTreeSet<u64>)> = Vec::new();
        for p in players {
            let Some(cid) = p.clan.as_ref().and_then(|c| c.clan_id).filter(|c| *c > 0) else { continue };
            let target = if region.is_wg() { p.wg_region().unwrap_or(region) } else { region };
            if clans.get(target, cid).is_none() {
                if let Some((_, set)) = by_region.iter_mut().find(|(reg, _)| *reg == target) {
                    set.insert(cid as u64);
                } else {
                    by_region.push((target, std::collections::BTreeSet::from([cid as u64])));
                }
            }
        }
        if !by_region.is_empty() {
            let _ = tokio::time::timeout(Duration::from_secs(3), async {
                for (target, ids) in by_region {
                    let ids: Vec<u64> = ids.into_iter().collect();
                    if let Some(a) = r.lookup(target, Vec::new(), Vec::new(), ids, 0).await {
                        for h in a.ladders.into_iter().filter(|h| h.fresh(relay::LADDER_FRESH) && relay::ladder_sound(&h.data) && h.id == h.data.clan_id as u64) {
                            clans.insert_aged(target, h.data, h.age);
                        }
                    }
                }
            })
            .await;
        }
    }
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
    let got = fetch::fetch_full_inputs(clients, region, players, opts, now, &mut clans, tries).await;
    if let Err(e) = tokio::task::block_in_place(|| clans.save()) {
        eprintln!("军团缓存保存失败: {e:#}");
    }
    got
}

struct RelaySlot {
    region: game::Region,
    heard: Option<tokio::sync::oneshot::Receiver<()>>,
    late: Option<tokio::task::JoinHandle<Option<relay::Answer>>>,
    ticket: Option<String>,
    sink: Option<Arc<Mutex<relay::Sink>>>,
    heard_ok: bool,
}

/// Groups resolved account ids by the realm whose shared cache holds them; omits realms with zero players.
fn relay_buckets(battle_region: game::Region, cw: bool, players: &[fetch::RawPlayer]) -> Vec<(game::Region, Vec<u64>)> {
    let mut buckets: Vec<(game::Region, Vec<u64>)> = Vec::new();
    for (i, id) in relay::ids(players) {
        let target = if cw {
            let Some(real) = players[i].wg_region() else { continue };
            real
        } else if battle_region.is_wg() {
            players[i].wg_region().unwrap_or(battle_region)
        } else {
            battle_region
        };
        if let Some((_, list)) = buckets.iter_mut().find(|(r, _)| *r == target) {
            list.push(id);
        } else {
            buckets.push((target, vec![id]));
        }
    }
    if let Some(pos) = buckets.iter().position(|(r, _)| *r == battle_region) {
        let home = buckets.remove(pos);
        buckets.insert(0, home);
    }
    buckets
}

async fn wait_for_slots(slots: &mut [RelaySlot], asked_at: tokio::time::Instant, initial_deadline: tokio::time::Instant) -> (Vec<relay::Answer>, bool) {
    use std::future::Future;
    let mut current_deadline = initial_deadline;
    let mut sleep = std::pin::pin!(tokio::time::sleep_until(current_deadline));
    let mut answers = Vec::new();
    let timed_out = std::future::poll_fn(|cx| {
        let mut pending = false;
        for slot in slots.iter_mut() {
            if let Some(heard) = slot.heard.as_mut() {
                match std::pin::Pin::new(heard).poll(cx) {
                    std::task::Poll::Ready(Ok(())) => {
                        slot.heard = None;
                        slot.heard_ok = true;
                    }
                    std::task::Poll::Ready(Err(_)) => slot.heard = None,
                    std::task::Poll::Pending => {}
                }
            }
            if let Some(job) = slot.late.as_mut() {
                match std::pin::Pin::new(job).poll(cx) {
                    std::task::Poll::Ready(res) => {
                        slot.late = None;
                        slot.heard = None;
                        slot.heard_ok = false;
                        if let Ok(Some(ans)) = res {
                            slot.ticket = ans.ticket.clone();
                            answers.push(ans);
                        }
                    }
                    std::task::Poll::Pending => pending = true,
                }
            }
        }
        let desired_deadline = if slots.iter().any(|s| s.late.is_some() && s.heard_ok) {
            initial_deadline.max(asked_at + Duration::from_millis(relay::HEARD_MS))
        } else {
            initial_deadline
        };
        if desired_deadline != current_deadline {
            current_deadline = desired_deadline;
            sleep.as_mut().reset(current_deadline);
        }
        if !pending {
            std::task::Poll::Ready(false)
        } else if sleep.as_mut().poll(cx).is_ready() {
            std::task::Poll::Ready(true)
        } else {
            std::task::Poll::Pending
        }
    })
    .await;
    (answers, timed_out)
}

async fn send_up_all(relay: Option<&Arc<Relay>>, slots: &mut [RelaySlot], flush_clans: bool) {
    for slot in slots {
        send_up(relay, &mut slot.ticket, &mut slot.late, &slot.sink, flush_clans).await;
    }
}

/// What this battle fetched from vortex goes to the shared cache under its lookup's ticket, also when that answer
/// came after the hedge; without a ticket it is dropped (the cache would not take it).
async fn send_up(
    relay: Option<&Arc<Relay>>,
    ticket: &mut Option<String>,
    late: &mut Option<tokio::task::JoinHandle<Option<relay::Answer>>>,
    sink: &Option<Arc<Mutex<relay::Sink>>>,
    flush_clans: bool,
) {
    let (Some(r), Some(sink)) = (relay, sink) else { return };
    if let Some(job) = late.take_if(|j| j.is_finished()) {
        *ticket = job.await.ok().flatten().and_then(|a| a.ticket);
    }
    // no ticket yet: what was fetched stays in the sink for a late answer that brings one
    let Some(t) = ticket.clone() else { return };
    let (stats, clans, deltas) = {
        let mut s = sink.lock().unwrap();
        let stats = std::mem::take(&mut s.stats);
        let clans = if flush_clans { std::mem::take(&mut s.clans) } else { Vec::new() };
        let deltas = std::mem::take(&mut s.deltas);
        (stats, clans, deltas)
    };
    if stats.is_empty() && clans.is_empty() && deltas.is_empty() {
        return;
    }
    let r = r.clone();
    tokio::spawn(async move { r.upload(&t, stats, clans, deltas).await });
}

/// The battle record /history reads and the `seats` the models were given (JSON of `seat::plan_view`; `history::seats`
/// reads them), then every live line so far. Returns the file, open for the lines to come.
/// Written beside the target and swapped in, so a reader never sees half a file.
pub(crate) fn write_log(path: &Path, battle: &str, seats: &str, live: &[String], research: &serde_json::Value) -> Result<std::fs::File> {
    let mut text = format!("{{\"battle\":{battle},\"seats\":{seats}}}\n");
    if !research.is_null() {
        let extra = research.to_string();
        if extra.len() <= 6 << 20 && text.len() + extra.len() + 16 <= 16 << 20 {
            text.truncate(text.len() - 2);
            text.push_str(",\"research\":");
            text.push_str(&extra);
            text.push_str("}\n");
        }
    }
    // After settlement the served frame deliberately lacks research_labels. Keep the
    // written tail (including the closing stake before settlement) across late refreshes.
    let settled = live.iter().rev().take(2).find_map(|s| {
        let line: serde_json::Value = serde_json::from_str(s).ok()?;
        (line["live"]["settled"] == true).then_some(line)
    });
    if let Some(served) = settled.filter(|_| !research.is_null()) {
        let original = bounded_log(path)?;
        let (_, body) = original.split_once('\n').ok_or_else(|| anyhow::anyhow!("首行不完整"))?;
        let mut last: serde_json::Value = serde_json::from_str(body.lines().next_back().unwrap_or_default())?;
        if let Some(o) = last.as_object_mut() { o.remove("research_labels"); }
        anyhow::ensure!(last == served, "结算行已变化");
        text.push_str(body);
    } else {
        for line in live {
            text.push_str(line);
            text.push('\n');
        }
    }
    cache::replace(path, text)?;
    anyhow::ensure!(radar_core::own::file(path), "{} 不是普通文件", path.display());
    Ok(std::fs::OpenOptions::new().append(true).open(path)?)
}

fn bounded_log(path: &Path) -> Result<String> {
    use std::io::Read;
    anyhow::ensure!(radar_core::own::file(path), "日志路径变了");
    let mut original = String::new();
    std::fs::File::open(path)?.take((64 << 20) + 1).read_to_string(&mut original)?;
    anyhow::ensure!(original.len() <= 64 << 20, "日志太大");
    Ok(original)
}

/// The last publish might not have made it to disk yet. Update only the research
/// suffix of our own first line, keeping every byte of the actual logged inputs and frames.
fn finish_log(path: &Path, open: &std::fs::File, research: &serde_json::Value) -> Result<std::fs::File> {
    let meta = open.metadata()?;
    let unchanged = || -> Result<()> {
        anyhow::ensure!(radar_core::own::file(path), "日志路径变了");
        let now = path.metadata()?;
        anyhow::ensure!(now.len() == meta.len() && now.created()? == meta.created()? && now.modified()? == meta.modified()?, "日志已变化");
        Ok(())
    };
    unchanged()?;
    anyhow::ensure!(meta.len() <= 64 << 20, "日志太大");
    let original = bounded_log(path)?;
    anyhow::ensure!(original.len() as u64 == meta.len(), "日志长度变化");
    let Some((first, rest)) = original.split_once('\n') else { anyhow::bail!("首行不完整") };
    let Some((prefix, old)) = first.rsplit_once(",\"research\":") else { anyhow::bail!("没有采集字段") };
    anyhow::ensure!(old.strip_suffix('}').and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok()).is_some_and(|v| v.is_object()), "采集字段不完整");
    let extra = research.to_string();
    let text = format!("{prefix},\"research\":{extra}}}\n{rest}");
    anyhow::ensure!(extra.len() <= 6 << 20 && prefix.len() + extra.len() + 16 <= 16 << 20 && text.len() <= 64 << 20, "采集字段太大");
    unchanged()?;
    cache::replace(path, text)?;
    anyhow::ensure!(radar_core::own::file(path), "日志路径变了");
    Ok(std::fs::OpenOptions::new().append(true).open(path)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use radar_core::history::Settler;
    use std::collections::HashMap;

    static UNRECORDED_LOG_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    #[tokio::test]
    #[ignore = "needs the two CN replay streams and definitions in docs/testing.md"]
    async fn cn_roster_real_old_time_late_and_manual() {
        let fixtures = std::path::PathBuf::from(std::env::var_os("RADAR_MATCH_DIR").unwrap());
        let defs = std::path::PathBuf::from(std::env::var_os("RADAR_MATCH_DEFS").unwrap());
        let data = std::env::temp_dir().join(format!("radar-cn-recovery-{}", std::process::id()));
        let dir = data.join("model/export/defs");
        std::fs::create_dir_all(&dir).unwrap();
        let _clean = CleanDir(data.clone());
        std::fs::copy(defs.join("15_11_0.json"), dir.join("15_11_0.json")).unwrap();
        let file = data.join("tempArenaInfo.json");
        let temp = data.join("temp.wowsreplay");
        let header = std::fs::read(fixtures.join("arena0")).unwrap();
        let arena = arena::parse_arena_bytes(&header).unwrap();
        let raw = std::fs::read(fixtures.join("raw0")).unwrap();
        std::fs::write(&file, header).unwrap();
        std::fs::write(&temp, &raw[..61440]).unwrap();
        let stale = SystemTime::now() - Duration::from_millis(1_353_390);
        std::fs::File::options().write(true).open(&temp).unwrap().set_modified(stale).unwrap();
        let ids = tokio::time::timeout(Duration::from_secs(2), roster_ids(&arena, &data, &file, game::Region::Cn)).await.expect("valid roster ignored because of file time");
        assert_eq!(human_ids(&ids), 24);
        let vote = tokio::time::timeout(Duration::from_secs(2), roster_ids_wait(&arena, &data, &file, RosterWait::Vote)).await.expect("a guessed region needs the same verified CN roster");
        assert_eq!(region_from_roster(game::Region::Asia, RegionSource::Guessed, &arena.vehicles, &vote), game::Region::Cn);
        let mut players: Vec<_> = arena.vehicles.iter().map(|v| fetch::RawPlayer::new(&v.name)).collect();
        players[0].status = fetch::Status::Ready;
        players[1].status = fetch::Status::Hidden;
        players[2].pending.push("stats".into());
        players[3].account_id = Some(ids[&players[3].name].human.unwrap().to_string());
        let opts = fetch::Options::default();
        let mut retry = CnRosterRetry::default();
        std::fs::copy(fixtures.join("raw1"), &temp).unwrap();
        assert!(retry.recover(&arena, &data, &file, None, &players, opts, true).is_none());
        std::fs::write(&temp, &raw[..61440]).unwrap();
        let manual = retry.recover(&arena, &data, &file, None, &players, opts, true).unwrap();
        assert_eq!(manual.need_stats.iter().filter(|&&n| n).count(), 21);
        assert!(manual.players[3..].iter().all(|p| p.account_id.is_some()));
        let auto = CnRosterRetry::default().recover(&arena, &data, &file, None, &players, opts, false).unwrap();
        assert_eq!(auto.need_stats.iter().filter(|&&n| n).count(), 20);
        assert!(!auto.need_stats[..4].contains(&true));
        assert!(retry.recover(&arena, &data, &file, None, &auto.players, opts, false).is_none());
    }

    #[test]
    #[ignore = "requires the CN fixture streams in docs/testing.md"]
    fn cn_roster_recovers_a_late_file_and_a_replaced_handle_without_replaying_frames() {
        let fixtures = std::path::PathBuf::from(std::env::var_os("RADAR_MATCH_DIR").unwrap());
        let defs = std::path::PathBuf::from(std::env::var_os("RADAR_MATCH_DEFS").unwrap());
        let data = std::env::temp_dir().join(format!("radar-cn-reconnect-{}", std::process::id()));
        let dir = data.join("model/export/defs");
        std::fs::create_dir_all(&dir).unwrap();
        let _clean = CleanDir(data.clone());
        std::fs::copy(defs.join("15_11_0.json"), dir.join("15_11_0.json")).unwrap();
        let file = data.join("tempArenaInfo.json");
        let temp = data.join("temp.wowsreplay");
        std::fs::copy(fixtures.join("arena0"), &file).unwrap();
        let arena = arena::read_arena(&file).unwrap();
        let raw = std::fs::read(fixtures.join("raw0")).unwrap();
        let players: Vec<_> = arena.vehicles.iter().map(|v| fetch::RawPlayer::new(&v.name)).collect();
        let view = battle::build(&arena, game::Region::Cn, players.clone(), &ships::Catalog::load_for(None, false), &Default::default());
        let mut feed = LiveFeed::waiting_for_cn(&arena, &view, &models_dir(&data), &data.join("expected.json"), None).unwrap();
        let opts = fetch::Options::default();
        let mut retry = CnRosterRetry::default();
        assert!(retry.recover(&arena, &data, &file, Some(&mut feed), &players, opts, false).is_none());
        std::fs::copy(fixtures.join("raw1"), &temp).unwrap();
        assert_eq!(late_vote(&arena, &data, &file, game::Region::Asia), None);
        assert!(retry.recover(&arena, &data, &file, Some(&mut feed), &players, opts, true).is_none());
        assert!(!feed.attached());
        std::fs::write(&temp, &raw[..61440]).unwrap();
        assert_eq!(late_vote(&arena, &data, &file, game::Region::Asia), Some(game::Region::Cn));
        retry.last_disk = None;
        let plan = retry.recover(&arena, &data, &file, Some(&mut feed), &players, opts, false).unwrap();
        assert_eq!(plan.need_stats, vec![true; 24]);
        assert!(matches!(feed.poll().unwrap(), Poll::Line(_)));
        assert!(matches!(feed.poll().unwrap(), Poll::Idle));
        std::fs::rename(&temp, data.join("disconnected")).unwrap();
        std::fs::write(&temp, &raw[..262144]).unwrap();
        retry.last_disk = None;
        assert!(retry.recover(&arena, &data, &file, Some(&mut feed), &plan.players, opts, false).is_none());
        assert!(matches!(feed.poll().unwrap(), Poll::Line(_)), "a replacement with the same prefix must resume");
        assert!(matches!(feed.poll().unwrap(), Poll::Idle));
    }

    /// Exercise the actual 20 s timeout, fetch channel, live reader and publication, with no remote players queried.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "uses real CN fixtures and the 20-second opening timeout"]
    async fn cn_roster_late_round_trips_through_the_battle_loop() {
        let run = |manual: bool| async move {
            let fixtures = std::path::PathBuf::from(std::env::var_os("RADAR_MATCH_DIR").unwrap());
            let defs = std::path::PathBuf::from(std::env::var_os("RADAR_MATCH_DEFS").unwrap());
            let data = std::env::temp_dir().join(format!("radar-cn-loop-{manual}-{}", std::process::id()));
            let _clean = CleanDir(data.clone());
            let dir = data.join("model/export/defs");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::copy(defs.join("15_11_0.json"), dir.join("15_11_0.json")).unwrap();
            std::fs::write(data.join("expected.json"), r#"{"data":{"3248404240":{"average_damage_dealt":50000.0,"average_frags":0.8,"win_rate":50.0}}}"#).unwrap();
            let file = data.join("tempArenaInfo.json");
            let temp = data.join("temp.wowsreplay");
            std::fs::copy(fixtures.join("arena0"), &file).unwrap();
            std::fs::copy(fixtures.join("raw1"), &temp).unwrap();
            let arena = arena::read_arena(&file).unwrap();
            let state = Arc::new(Mutex::new(Served::default()));
            let mut settle = Settle { settler: Settler::new(data.clone(), data.join("no-replays"), None), current: String::new(), state: state.clone(), learner: None };
            let mut ticks = 0;
            let mut rounds = Vec::new();
            let battle = one_battle_with(&file, arena, game::Region::Cn, RegionSource::Detected, &data, fetch::Options::default(), false, None, None, None, &[], &state, &data, &mut settle, || {
                ticks += 1;
                let mut s = state.lock().unwrap();
                if ticks == 2 {
                    assert!(s.live.is_empty(), "no frames from the other battle");
                    std::fs::copy(fixtures.join("raw0"), &temp).unwrap();
                    s.refresh = manual;
                }
                let v: serde_json::Value = serde_json::from_str(s.battle.as_ref().unwrap()).unwrap();
                let ready = ["allies", "enemies"].iter().flat_map(|side| v[*side]["players"].as_array().unwrap()).filter(|p| p["status"] == "ready").count();
                ticks > 16 || (ready == 24 && !s.live.is_empty())
            }, fetch::Clients::new().unwrap(), |_, _, plan, _, tx, refresh| {
                rounds.push(plan.players.iter().filter(|p| p.account_id.is_some()).count());
                async move {
                    for (i, p) in plan.players.iter().enumerate().filter(|(i, _)| plan.need_stats[*i]) {
                        let mut row = p.clone();
                        if p.account_id.is_some() { row.status = fetch::Status::Ready; }
                        let _ = tx.send((i, fetch::Update::Stats(row), refresh));
                    }
                }
            });
            tokio::time::timeout(Duration::from_secs(40), battle).await.unwrap().unwrap();
            assert_eq!(rounds, [0, 24]);
            assert!(ticks <= 16, "did not recover both stats and live frames");
        };
        tokio::join!(run(false), run(true));
    }

    #[test]
    fn late_refresh_keeps_the_settlement_after_the_closing_stake() {
        let dir = std::env::temp_dir().join(format!("radar-late-research-{}",std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path=dir.join("20261219_120000.jsonl");
        let r=serde_json::json!({"battle_meta":{"schema_version":1},"quality":{}});
        let frame=r#"{"live":{"p":0.5},"stake":"aa"}"#.to_owned();
        let closing=r#"{"stake":"bb"}"#.to_owned();
        let settled=r#"{"live":{"settled":true}}"#.to_owned();
        let labels=serde_json::json!({"battle_meta":{},"results":{"result_source":"commonList","winner_team":0}});
        let disk=serde_json::json!({"live":{"settled":true},"research_labels":labels.to_string()}).to_string();
        let mut out=write_log(&path,"{}","null",&[frame.clone(),closing.clone()],&r).unwrap();
        writeln!(out,"{disk}").unwrap();
        drop(out);
        write_log(&path,"{\"refreshed\":true}","null",&[frame,settled,closing.clone()],&r).unwrap();
        let pack=radar_core::log_pack::pack(&std::fs::read(&path).unwrap()).unwrap();
        assert!(radar_core::seal::closed(&pack));
        let log=radar_core::log_pack::unpack(&pack).unwrap();
        assert_eq!(radar_core::research::read(&log).unwrap()["results"]["winner_team"],0);
        assert!(std::str::from_utf8(&log).unwrap().ends_with(&format!("{closing}\n{disk}\n")));
    }

    #[test]
    fn closing_research_preserves_the_written_header_and_refuses_another_log() {
        let dir = std::env::temp_dir().join(format!("radar-research-{}",std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path=dir.join("20261219_120000.jsonl");
        let r=serde_json::json!({"inputs":[]});
        let mut log=write_log(&path,"{\"win\":0.42}","null",&[],&r).unwrap();
        writeln!(log,"{{\"stake\":\"00\"}}").unwrap();
        let data=serde_json::json!({"inputs":[1]});
        let current=finish_log(&path,&log,&data).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(),"{\"battle\":{\"win\":0.42},\"seats\":null,\"research\":{\"inputs\":[1]}}\n{\"stake\":\"00\"}\n");
        cache::replace(&path,"another log").unwrap();
        assert!(finish_log(&path,&current,&data).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(),"another log");
    }

    #[test]
    fn only_a_recorded_battle_is_logged_in_the_history() {
        let at = |group: &str, per_team: u64| {
            let json = format!(r#"{{"vehicles":[{{"id":1,"name":"a","relation":0,"shipId":1}}],"matchGroup":"{group}","playersPerTeam":{per_team}}}"#);
            log_path(Path::new("live-log"), &arena::parse_arena_bytes(json.as_bytes()).unwrap(), "13.12.2026 23:57:39", true)
        };
        assert_eq!(at("pvp", 12), Path::new("live-log").join("20261213_235739.jsonl"));
        assert_eq!(at("ranked", 7), Path::new("live-log").join("20261213_235739.jsonl"));
        assert!(!at("pvp", 1).starts_with("live-log") && !at("cooperative", 12).starts_with("live-log"));
        // an operation beside the history, for the upload; nowhere kept with the switch off
        assert_eq!(at("pve", 7), Path::new("live-log-ops").join("20261213_235739.jsonl"));
        let json = r#"{"vehicles":[{"id":1,"name":"a","relation":0,"shipId":1}],"matchGroup":"pve","playersPerTeam":7}"#;
        assert!(!log_path(Path::new("live-log"), &arena::parse_arena_bytes(json.as_bytes()).unwrap(), "13.12.2026 23:57:39", false).starts_with("live-log-ops"));
    }

    #[tokio::test]
    async fn cached_rows_do_not_wait_for_an_unknown_ship_or_new_expected_values() {
        let _guard = UNRECORDED_LOG_LOCK.lock().await;
        let data = std::env::temp_dir().join(format!("potato-radar-first-rows-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        // a ship the catalogue knows, one it does not, and expected values from two days ago
        let file = data.join("tempArenaInfo.json");
        std::fs::write(&file, r#"{"vehicles":[{"id":1,"name":"a","relation":0,"shipId":3248404240},{"id":2,"name":"b","relation":2,"shipId":1}],"matchGroup":"pvp"}"#).unwrap();
        let expected = data.join("expected.json");
        std::fs::write(&expected, r#"{"data":{"3248404240":{"average_damage_dealt":50000.0,"average_frags":0.8,"win_rate":50.0}}}"#).unwrap();
        std::fs::File::options().write(true).open(&expected).unwrap().set_modified(SystemTime::now() - Duration::from_secs(2 * 86_400)).unwrap();
        // both players are in the cache
        let (region, opts, names) = (game::Region::Asia, fetch::Options::default(), ["a", "b"].map(String::from));
        let fought = fetch::Combat { battles: 100, wins: 50, damage: 5_000_000, frags: 80, ..Default::default() };
        let player = |name: &String| fetch::RawPlayer { account_id: Some("1".into()), status: fetch::Status::Ready, overall: fought, ships: HashMap::from([("3248404240".into(), fought)]), ..fetch::RawPlayer::new(name) };
        let mut cache = cache::PlayerCache::load(Some(data.join("players.json")));
        let plan = cache.plan(region, &names, opts, cache::KEEP_SECS);
        cache.store(region, &plan, &names.each_ref().map(player), opts, true);
        cache.save().unwrap();

        // Both remote tables hang indefinitely: local cached rows and pre-battle forecast still publish immediately.
        let run_once = || async {
            let state = Arc::new(Mutex::new(Served::default()));
            let mut settle = Settle { settler: Settler::new(data.clone(), data.join("no-replays"), None), current: String::new(), state: state.clone(), learner: None };
            let mut clients = fetch::Clients::new().unwrap();
            clients.wg.answer = Some(Arc::new(|_| (Duration::from_secs(600), None)));
            let battle = one_battle_with(
                &file,
                arena::read_arena(&file).unwrap(),
                region,
                RegionSource::Detected,
                &data,
                opts,
                false,
                None,
                None,
                None,
                &[],
                &state,
                &data,
                &mut settle,
                || true,
                clients,
                |_clients, _region, _plan, _opts, _tx, _refresh| async {},
            );
            battle.await.unwrap();
            let shown = state.lock().unwrap().battle.take().unwrap();
            serde_json::from_str::<serde_json::Value>(&shown).unwrap()
        };
        let shown = run_once().await;
        std::fs::remove_file(&expected).unwrap();
        let without = &run_once().await["allies"]["players"][0];
        std::fs::remove_dir_all(&data).unwrap();
        let (a, b) = (&shown["allies"]["players"][0], &shown["enemies"]["players"][0]);
        assert!(a["pending"] == serde_json::json!([]) && b["pending"] == serde_json::json!([]), "{a}\n{b}");
        assert!(a["score"].is_number() && b["overall"]["battles"] == 100 && b["ship"]["name"] == "Unknown ship");
        // without any expected values: the stats, and no score
        assert!(without["overall"]["battles"] == 100 && without["score"].is_null() && without["pending"] == serde_json::json!([]), "{without}");
        // P1-2a: pre-battle forecast does NOT wait for hanging ship/expected downloads!
        assert!(shown["pending"] == serde_json::json!([]), "global stats wait should clear immediately: {shown}");
        assert!(shown["win"]["margin"].as_f64().is_some_and(f64::is_finite), "expected finite win.margin: {}", shown["win"]);
    }

    #[test]
    fn the_log_can_be_rewritten_while_it_is_open() {
        let path = std::env::temp_dir().join(format!("potato-radar-log-{}.jsonl", std::process::id()));
        let mut log = write_log(&path, "{\"win\":1}", "null", &[], &serde_json::Value::Null).unwrap();
        writeln!(log, "{{\"clock\":1}}").unwrap();
        log = write_log(&path, "{\"win\":2}", "null", &["{\"clock\":1}".into()], &serde_json::Value::Null).unwrap();
        writeln!(log, "{{\"clock\":2}}").unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(text, "{\"battle\":{\"win\":2},\"seats\":null}\n{\"clock\":1}\n{\"clock\":2}\n");
    }

    #[test]
    fn ranked_numbers_move_the_pre_battle_odds() {
        // seven a side, all alike in random battles; ours are strong in ranked
        let vehicles: Vec<String> = (1..=14).map(|i| format!(r#"{{"id":{i},"name":"P{i}","relation":{},"shipId":3248404240}}"#, if i <= 7 { 1 } else { 2 })).collect();
        let arena = arena::parse_arena_bytes(format!(r#"{{"vehicles":[{}],"matchGroup":"ranked","playersPerTeam":7,"mapName":"spaces/00_CO_ocean"}}"#, vehicles.join(",")).as_bytes()).unwrap();
        let fought = fetch::Combat { battles: 2000, wins: 1000, damage: 100_000_000, frags: 1500, survived: 700 };
        let ship = fetch::Combat { battles: 200, wins: 100, damage: 10_000_000, frags: 150, survived: 70 };
        let raws = (1..=14).map(|i| fetch::RawPlayer { account_id: Some(i.to_string()), status: fetch::Status::Ready, overall: fought, solo: fought, ships: HashMap::from([("3248404240".to_string(), ship)]), ..fetch::RawPlayer::new(&format!("P{i}")) }).collect();
        let expected = HashMap::from([("3248404240".to_string(), expected::Expected { damage: 50_000.0, frags: 0.75, win_rate: 50.0 })]);
        let mut view = battle::build(&arena, game::Region::Asia, raws, &ships::Catalog::load(None), &expected);
        let line = |battles, wins| fetch::ranked::Line { battles, wins, damage: 0, xp: battles * 1200 };
        let strong = fetch::ranked::Ranked { solo: line(2000, 1000), rank: line(800, 480), ship_rank: line(100, 60), rank_pr: Some(1900.0), rank_pr_battles: 800.0, ..Default::default() };
        let ally = view.allies.players.iter().any(|p| p.account_id.as_deref() == Some("1"));
        let ours = if ally { &mut view.allies.players } else { &mut view.enemies.players };
        for p in ours.iter_mut() {
            fetch::ranked::attach(p, Some(strong.clone()));
        }
        let odds = |v: &battle::BattleView| forecast(None, v, "00_CO_ocean", &seat::Session::default(), None).margin.unwrap();
        // the row shows the random numbers and the ranked score; the models' copy reads the ranked win rates
        let (shown, read) = (odds(&view), odds(&for_models(&view)));
        assert!(read != shown, "{shown} {read}");
        assert!(if ally { read > shown } else { read < shown }, "{shown} {read}");
    }

    /// (`personal_cap`), and by nothing when it learned from a model that knew nobody (`personal::blind`).
    #[test]
    fn the_personal_correction_moves_the_forecast_by_half_a_logit_at_most() {
        use plan_a::personal::{self, Personal};
        // twelve a side, all alike; the user is P1
        let vehicles: Vec<String> = (1..=24).map(|i| format!(r#"{{"id":{i},"name":"P{i}","relation":{},"shipId":3248404240}}"#, if i == 1 { 0 } else if i <= 12 { 1 } else { 2 })).collect();
        let arena = arena::parse_arena_bytes(format!(r#"{{"vehicles":[{}],"matchGroup":"pvp","playersPerTeam":12,"mapName":"spaces/00_CO_ocean"}}"#, vehicles.join(",")).as_bytes()).unwrap();
        let fought = fetch::Combat { battles: 2000, wins: 1000, damage: 100_000_000, frags: 1500, survived: 700 };
        let ship = fetch::Combat { battles: 200, wins: 100, damage: 10_000_000, frags: 150, survived: 70 };
        let raws = (1..=24).map(|i| fetch::RawPlayer { account_id: Some(i.to_string()), status: fetch::Status::Ready, overall: fought, solo: fought, ships: HashMap::from([("3248404240".to_string(), ship)]), ..fetch::RawPlayer::new(&format!("P{i}")) }).collect();
        let expected = HashMap::from([("3248404240".to_string(), expected::Expected { damage: 50_000.0, frags: 0.75, win_rate: 50.0 })]);
        let view = battle::build(&arena, game::Region::Asia, raws, &ships::Catalog::load(None), &expected);
        let data = std::env::temp_dir().join(format!("potato-radar-cap-{}", std::process::id()));
        std::fs::create_dir_all(&data).unwrap();
        let logit = || {
            let p = forecast(Some(plan_a::Mode::NoApi), &view, "00_CO_ocean", &seat::Session::default(), Some(&data)).margin.unwrap();
            (p / (1.0 - p)).ln()
        };
        let hyper = plan_a::Mode::NoApi.hyper();
        let moved_with = |s0: f64, h0: f64, n_battles: u64, fresh: f64| {
            let mut me = Personal::new(hyper);
            (me.pre.s0, me.pre.h0, me.pre.n_battles) = (s0, h0, n_battles);
            personal::save(&me, &personal::file(&data, 1)).unwrap();
            logit() - fresh
        };
        let fresh = logit(); // no file yet
        let (up, down) = (moved_with(40.0, 5.0, 20, fresh), moved_with(-40.0, 5.0, 20, fresh));
        // a small one goes in whole: 1.5 / (5 + λ0)
        let small = moved_with(1.5, 5.0, 20, fresh);
        // 200 battles whose chances were all 50%: p(1 − p) = 0.25 each
        let weights = (1.0 - hyper.gamma.powi(200)) / (1.0 - hyper.gamma);
        let blind = moved_with(40.0, 0.25 * weights, 200, fresh);
        std::fs::remove_dir_all(&data).unwrap();
        assert!((up - 0.5).abs() < 1e-9 && (down + 0.5).abs() < 1e-9, "{up} {down}");
        assert!((small - 1.5 / (5.0 + hyper.lam0)).abs() < 1e-9, "{small}");
        assert!(blind.abs() < 1e-9, "{blind}");
    }

    #[test]
    fn non_finite_pre_battle_win_rate_becomes_none() {
        let arena = arena::parse_arena_bytes(br#"{"vehicles":[{"id":1,"name":"Player_01","relation":0,"shipId":3248404240}],"matchGroup":"pvp","playersPerTeam":1,"mapName":"spaces/00_CO_ocean"}"#).unwrap();
        let view = battle::build(&arena, game::Region::Asia, vec![fetch::RawPlayer::new("Player_01")], &ships::Catalog::load(None), &Default::default());
        let win = forecast(Some(plan_a::Mode::NoApi), &view, "00_CO_ocean", &seat::Session::default(), None);
        assert!(win.margin.is_none_or(f64::is_finite));
        assert!(win.margin.is_none());
        let old = forecast(None, &view, "00_CO_ocean", &seat::Session::default(), None);
        assert!(old.margin.is_none_or(f64::is_finite));
    }

    #[test]
    fn training_room_is_not_logged_in_history() {
        for per_team in [1u64, 3] {
            let json = format!(r#"{{"vehicles":[{{"id":1,"name":"Player_01","relation":0,"shipId":3248404240}}],"matchGroup":"pvp","playersPerTeam":{per_team},"mapName":"spaces/00_CO_ocean"}}"#);
            let arena = arena::parse_arena_bytes(json.as_bytes()).unwrap();
            assert!(!log_path(Path::new("live-log"), &arena, "13.12.2026 22:55:43", true).starts_with("live-log"));
        }
    }

    #[test]
    fn bot_padded_random_is_not_logged_in_history() {
        let json = r#"{"vehicles":[{"id":1,"name":"Player_01","relation":0,"shipId":3248404240},{"id":2,"name":":Bot_01:","relation":2,"shipId":3248404240}],"matchGroup":"pvp","playersPerTeam":12,"mapName":"spaces/46_Estuary"}"#;
        let arena = arena::parse_arena_bytes(json.as_bytes()).unwrap();
        assert!(!log_path(Path::new("live-log"), &arena, "16.12.2026 12:00:00", true).starts_with("live-log"));
    }

    #[test]
    fn sanitize_live_drops_broken_non_finite_objects() {
        let mut line = serde_json::json!({
            "clock": 10.0,
            "live": {
                "p": null,
                "own": { "with": null, "without": 0.5, "target": 0.0, "dealt": 0, "division": false },
                "risk": { "ours": 0.2, "theirs": null, "after": 0.5 },
                "ship_weights": [
                    { "account": 1, "dp": 0.1, "per_bar": 0.1 },
                    { "account": 2, "dp": null, "per_bar": null }
                ]
            }
        });
        sanitize_live(&mut line);
        assert!(line["live"]["own"].is_null());
        assert!(line["live"]["risk"].is_null());
        assert_eq!(line["live"]["ship_weights"].as_array().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn urgent_fallback_fills_failed_players_once_and_respects_window() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        struct MockUrgent {
            hits: AtomicUsize,
            blocked: AtomicBool,
            fail: bool,
        }

        impl UrgentSender for MockUrgent {
            fn can_send(&self) -> bool {
                !self.blocked.load(Ordering::Relaxed)
            }

            fn send_urgent(&self, _region: game::Region, _players: Vec<relay::UrgentPlayer>) -> std::pin::Pin<Box<dyn std::future::Future<Output = relay::UrgentOutcome> + Send + '_>> {
                Box::pin(async move {
                    self.hits.fetch_add(1, Ordering::Relaxed);
                    if self.fail {
                        return relay::UrgentOutcome::Failed;
                    }
                    tokio::time::sleep(Duration::from_millis(150)).await;
                    self.blocked.store(true, Ordering::Relaxed);
                    let ans: relay::UrgentAnswer = serde_json::from_value(serde_json::json!({
                        "unsupported": false,
                        "accounts": [{
                            "id": 2002,
                            "age": 0,
                            "trusted": true,
                            "data": {
                                "account": {
                                    "hidden": false,
                                    "pvp": {"battles": 500, "wins": 300, "damage": 30_000_000, "frags": 500, "survived": 200},
                                    "solo": {"battles": 400, "wins": 240, "damage": 24_000_000, "frags": 400, "survived": 160},
                                    "karma": null,
                                    "base_xp": null,
                                    "deep": null
                                },
                                "ships": {
                                    "3248404240": {"battles": 500, "wins": 300, "damage": 30_000_000, "frags": 500, "survived": 200}
                                }
                            }
                        }],
                        "names": {"enemy1": 2002}
                    }))
                    .unwrap();
                    relay::UrgentOutcome::Answer(ans)
                })
            }
        }

        let data = std::env::temp_dir().join(format!("potato-radar-urgent-ob-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("expected.json"), r#"{"data":{"3248404240":{"average_damage_dealt":50000.0,"average_frags":0.8,"win_rate":50.0}}}"#).unwrap();

        let file = data.join("tempArenaInfo.json");
        std::fs::write(&file, r#"{"vehicles":[{"id":1,"name":"Ally1","relation":0,"shipId":3248404240},{"id":2,"name":"Enemy1","relation":2,"shipId":3248404240}],"matchGroup":"pvp","dateTime":"18.12.2026 04:00:00"}"#).unwrap();
        let fought = fetch::Combat { battles: 500, wins: 250, damage: 25_000_000, frags: 400, survived: 180 };
        let ally = fetch::RawPlayer { account_id: Some("1001".into()), status: fetch::Status::Ready, overall: fought, solo: fought, ships: HashMap::from([("3248404240".into(), fought)]), ..fetch::RawPlayer::new("Ally1") };
        let mut cache = cache::PlayerCache::load(Some(data.join("players.json")));
        let plan = cache.plan(game::Region::Asia, &["Ally1".into()], fetch::Options::default(), cache::KEEP_SECS);
        cache.store(game::Region::Asia, &plan, &[ally], fetch::Options::default(), true);
        cache.save().unwrap();

        let mock = Arc::new(MockUrgent { hits: AtomicUsize::new(0), blocked: AtomicBool::new(false), fail: false });
        let urgent: Arc<dyn UrgentSender> = mock.clone();
        let state = Arc::new(Mutex::new(Served::default()));
        let mut settle = Settle { settler: Settler::new(data.clone(), data.join("no-replays"), None), current: String::new(), state: state.clone(), learner: None };
        let opts = fetch::Options::default();

        // First battle: Enemy1 fails normal fetch -> shows pending "stats"+"urgent" & "服务器代查中" -> urgent fills Enemy1
        let mut ticks = 0usize;
        let saw_pending = Arc::new(AtomicUsize::new(0));
        let saw_pending_chk = saw_pending.clone();
        let state_check = state.clone();
        one_battle_with(
            &file,
            arena::read_arena(&file).unwrap(),
            game::Region::Asia,
            RegionSource::Detected,
            &data,
            opts,
            false,
            None,
            None,
            Some(urgent.clone()),
            &[],
            &state,
            &data,
            &mut settle,
            move || {
                ticks += 1;
                let guard = state_check.lock().unwrap();
                let parsed = guard.battle.as_ref().and_then(|b| serde_json::from_str::<serde_json::Value>(b).ok());
                if let Some(v) = &parsed {
                    let e = &v["enemies"]["players"][0];
                    if e["error"] == "服务器代查中" && e["pending"] == serde_json::json!(["stats", "urgent"]) {
                        saw_pending_chk.fetch_add(1, Ordering::Relaxed);
                    }
                }
                let ready = parsed.is_some_and(|v| v["enemies"]["players"][0]["status"] == "ready");
                ready || ticks > 20
            },
            fetch::Clients::new().unwrap(),
            |_clients, _region, plan, _opts, tx, refresh| async move {
                for (i, need) in plan.need_stats.iter().enumerate() {
                    if *need {
                        let mut p = plan.players[i].clone();
                        p.status = fetch::Status::Unavailable;
                        p.error = Some("战绩服务连接失败：Vortex 超时".into());
                        p.transient = false;
                        drop(tx.send((i, fetch::Update::Stats(p), refresh)));
                    }
                }
            },
        )
        .await
        .unwrap();

        let battle_json: serde_json::Value = serde_json::from_str(state.lock().unwrap().battle.as_deref().unwrap()).unwrap();
        assert!(saw_pending.load(Ordering::Relaxed) >= 1, "pending state with 服务器代查中 must be published while urgent runs");
        assert_eq!(battle_json["enemies"]["players"][0]["status"], "ready", "{battle_json}");
        assert_eq!(battle_json["enemies"]["players"][0]["account_id"], "2002");
        assert!(battle_json["enemies"]["players"][0]["pending"].as_array().unwrap().is_empty());
        assert_eq!(mock.hits.load(Ordering::Relaxed), 1);
        assert!(!urgent.can_send());

        // Second battle with another uncached player inside the 15-minute window: urgent must NOT fire again
        std::fs::write(&file, r#"{"vehicles":[{"id":1,"name":"Ally1","relation":0,"shipId":3248404240},{"id":2,"name":"Enemy2","relation":2,"shipId":3248404240}],"matchGroup":"pvp","dateTime":"18.12.2026 04:05:00"}"#).unwrap();
        let mut ticks2 = 0usize;
        one_battle_with(
            &file,
            arena::read_arena(&file).unwrap(),
            game::Region::Asia,
            RegionSource::Detected,
            &data,
            opts,
            false,
            None,
            None,
            Some(urgent),
            &[],
            &state,
            &data,
            &mut settle,
            move || {
                ticks2 += 1;
                ticks2 > 2
            },
            fetch::Clients::new().unwrap(),
            |_clients, _region, plan, _opts, tx, refresh| async move {
                for (i, need) in plan.need_stats.iter().enumerate() {
                    if *need {
                        let mut p = plan.players[i].clone();
                        p.status = fetch::Status::Unavailable;
                        p.error = Some("战绩服务连接失败：Vortex 超时".into());
                        p.transient = false;
                        drop(tx.send((i, fetch::Update::Stats(p), refresh)));
                    }
                }
            },
        )
        .await
        .unwrap();
        let battle2: serde_json::Value = serde_json::from_str(state.lock().unwrap().battle.as_deref().unwrap()).unwrap();
        assert_eq!(battle2["enemies"]["players"][0]["status"], "unavailable");
        assert_eq!(battle2["enemies"]["players"][0]["error"], "战绩服务连接失败：Vortex 超时");
        assert!(battle2["enemies"]["players"][0]["pending"].as_array().unwrap().is_empty());
        assert_eq!(mock.hits.load(Ordering::Relaxed), 1);

        // Third battle with a fresh urgent sender that returns Failed: pending clears and original error returns
        let mock_fail = Arc::new(MockUrgent { hits: AtomicUsize::new(0), blocked: AtomicBool::new(false), fail: true });
        std::fs::write(&file, r#"{"vehicles":[{"id":1,"name":"Ally1","relation":0,"shipId":3248404240},{"id":2,"name":"Enemy3","relation":2,"shipId":3248404240}],"matchGroup":"pvp","dateTime":"18.12.2026 04:10:00"}"#).unwrap();
        let mut ticks3 = 0usize;
        let state_fail = state.clone();
        one_battle_with(
            &file,
            arena::read_arena(&file).unwrap(),
            game::Region::Asia,
            RegionSource::Detected,
            &data,
            opts,
            false,
            None,
            None,
            Some(mock_fail.clone() as Arc<dyn UrgentSender>),
            &[],
            &state,
            &data,
            &mut settle,
            move || {
                ticks3 += 1;
                let cleared = state_fail
                    .lock()
                    .unwrap()
                    .battle
                    .as_ref()
                    .and_then(|b| serde_json::from_str::<serde_json::Value>(b).ok())
                    .is_some_and(|v| v["enemies"]["players"][0]["pending"] == serde_json::json!([]));
                (ticks3 >= 2 && cleared) || ticks3 > 20
            },
            fetch::Clients::new().unwrap(),
            |_clients, _region, plan, _opts, tx, refresh| async move {
                for (i, need) in plan.need_stats.iter().enumerate() {
                    if *need {
                        let mut p = plan.players[i].clone();
                        p.status = fetch::Status::Unavailable;
                        p.error = Some("战绩服务连接失败：Vortex 超时".into());
                        p.transient = false;
                        drop(tx.send((i, fetch::Update::Stats(p), refresh)));
                    }
                }
            },
        )
        .await
        .unwrap();
        let battle3: serde_json::Value = serde_json::from_str(state.lock().unwrap().battle.as_deref().unwrap()).unwrap();
        assert_eq!(battle3["enemies"]["players"][0]["status"], "unavailable");
        assert_eq!(battle3["enemies"]["players"][0]["error"], "战绩服务连接失败：Vortex 超时");
        assert!(battle3["enemies"]["players"][0]["pending"].as_array().unwrap().is_empty());
        assert_eq!(mock_fail.hits.load(Ordering::Relaxed), 1);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn next_battle_during_urgent_does_not_persist_pending_error_to_log() {
        struct SlowUrgent;
        impl UrgentSender for SlowUrgent {
            fn can_send(&self) -> bool {
                true
            }
            fn send_urgent(&self, _region: game::Region, _players: Vec<relay::UrgentPlayer>) -> std::pin::Pin<Box<dyn std::future::Future<Output = relay::UrgentOutcome> + Send + '_>> {
                Box::pin(async {
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    relay::UrgentOutcome::Failed
                })
            }
        }

        let data = std::env::temp_dir().join(format!("potato-radar-urgent-early-exit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("expected.json"), r#"{"data":{"3248404240":{"average_damage_dealt":50000.0,"average_frags":0.8,"win_rate":50.0}}}"#).unwrap();
        let file = data.join("tempArenaInfo.json");
        std::fs::write(&file, r#"{"vehicles":[{"id":1,"name":"Ally1","relation":0,"shipId":3248404240},{"id":2,"name":"Enemy1","relation":2,"shipId":3248404240}],"matchGroup":"pvp","dateTime":"18.12.2026 04:00:00"}"#).unwrap();

        let state = Arc::new(Mutex::new(Served::default()));
        let mut settle = Settle { settler: Settler::new(data.clone(), data.join("no-replays"), None), current: String::new(), state: state.clone(), learner: None };
        let mut ticks = 0usize;
        one_battle_with(
            &file,
            arena::read_arena(&file).unwrap(),
            game::Region::Asia,
            RegionSource::Detected,
            &data,
            fetch::Options::default(),
            false,
            None,
            None,
            Some(Arc::new(SlowUrgent)),
            &[],
            &state,
            &data,
            &mut settle,
            move || {
                ticks += 1;
                ticks >= 2
            },
            fetch::Clients::new().unwrap(),
            |_clients, _region, plan, _opts, tx, refresh| async move {
                for (i, need) in plan.need_stats.iter().enumerate() {
                    if *need {
                        let mut p = plan.players[i].clone();
                        p.status = fetch::Status::Unavailable;
                        p.error = Some("战绩服务连接失败：Vortex 超时".into());
                        p.transient = false;
                        drop(tx.send((i, fetch::Update::Stats(p), refresh)));
                    }
                }
            },
        )
        .await
        .unwrap();

        let log_text = std::fs::read_to_string(data.join("20261218_040000.jsonl")).unwrap();
        let first_line: serde_json::Value = serde_json::from_str(log_text.lines().next().unwrap()).unwrap();
        assert_eq!(first_line["battle"]["enemies"]["players"][0]["error"], "战绩服务连接失败：Vortex 超时");
        assert_eq!(first_line["battle"]["enemies"]["players"][0]["pending"], serde_json::json!([]));
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn urgent_skipped_in_operation_battle() {
        let _guard = UNRECORDED_LOG_LOCK.lock().await;
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct CountingUrgent {
            hits: AtomicUsize,
        }

        impl UrgentSender for CountingUrgent {
            fn can_send(&self) -> bool {
                true
            }

            fn send_urgent(&self, _region: game::Region, _players: Vec<relay::UrgentPlayer>) -> std::pin::Pin<Box<dyn std::future::Future<Output = relay::UrgentOutcome> + Send + '_>> {
                Box::pin(async move {
                    self.hits.fetch_add(1, Ordering::Relaxed);
                    relay::UrgentOutcome::Failed
                })
            }
        }

        let data = std::env::temp_dir().join(format!("potato-radar-urgent-pve-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("expected.json"), r#"{"data":{"3248404240":{"average_damage_dealt":50000.0,"average_frags":0.8,"win_rate":50.0}}}"#).unwrap();
        let file = data.join("tempArenaInfo.json");
        std::fs::write(&file, r#"{"vehicles":[{"id":1,"name":"Ally1","relation":0,"shipId":3248404240},{"id":2,"name":"IDS_OP_10_EN_0101","relation":2,"shipId":3248404240},{"id":3,"name":"IDS_OP_10_EN_0102","relation":2,"shipId":3248404240}],"matchGroup":"pve","dateTime":"18.12.2026 04:00:00"}"#).unwrap();

        let mock = Arc::new(CountingUrgent { hits: AtomicUsize::new(0) });
        let urgent: Arc<dyn UrgentSender> = mock.clone();
        let state = Arc::new(Mutex::new(Served::default()));
        let mut settle = Settle { settler: Settler::new(data.clone(), data.join("no-replays"), None), current: String::new(), state: state.clone(), learner: None };
        let mut ticks = 0usize;
        one_battle_with(
            &file,
            arena::read_arena(&file).unwrap(),
            game::Region::Asia, RegionSource::Detected,
            &data,
            fetch::Options::default(),
            false,
            None,
            None,
            Some(urgent),
            &[],
            &state,
            &data,
            &mut settle,
            move || {
                ticks += 1;
                ticks > 2
            },
            fetch::Clients::new().unwrap(),
            |_clients, _region, plan, _opts, tx, refresh| async move {
                for (i, need) in plan.need_stats.iter().enumerate() {
                    if *need {
                        let mut p = plan.players[i].clone();
                        p.status = fetch::Status::Unavailable;
                        p.error = Some("战绩服务连接失败：Vortex 超时".into());
                        p.transient = false;
                        drop(tx.send((i, fetch::Update::Stats(p), refresh)));
                    }
                }
            },
        )
        .await
        .unwrap();

        let _ = std::fs::remove_dir_all(&data);
        assert_eq!(mock.hits.load(Ordering::Relaxed), 0, "operation battle must not send urgent requests");
    }

    #[tokio::test]
    async fn urgent_skipped_in_pve_premade_battle() {
        let _guard = UNRECORDED_LOG_LOCK.lock().await;
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct CountingUrgent {
            hits: AtomicUsize,
        }

        impl UrgentSender for CountingUrgent {
            fn can_send(&self) -> bool {
                true
            }

            fn send_urgent(&self, _region: game::Region, _players: Vec<relay::UrgentPlayer>) -> std::pin::Pin<Box<dyn std::future::Future<Output = relay::UrgentOutcome> + Send + '_>> {
                Box::pin(async move {
                    self.hits.fetch_add(1, Ordering::Relaxed);
                    relay::UrgentOutcome::Failed
                })
            }
        }

        let data = std::env::temp_dir().join(format!("potato-radar-urgent-pve-premade-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("expected.json"), r#"{"data":{"3248404240":{"average_damage_dealt":50000.0,"average_frags":0.8,"win_rate":50.0}}}"#).unwrap();
        let file = data.join("tempArenaInfo.json");
        std::fs::write(&file, r#"{"vehicles":[{"id":1,"name":"Ally1","relation":0,"shipId":3248404240},{"id":2,"name":"IDS_OP_10_EN_0101","relation":2,"shipId":3248404240}],"matchGroup":"pve_premade","dateTime":"18.12.2026 04:00:00"}"#).unwrap();

        let mock = Arc::new(CountingUrgent { hits: AtomicUsize::new(0) });
        let urgent: Arc<dyn UrgentSender> = mock.clone();
        let state = Arc::new(Mutex::new(Served::default()));
        let mut settle = Settle { settler: Settler::new(data.clone(), data.join("no-replays"), None), current: String::new(), state: state.clone(), learner: None };
        let mut ticks = 0usize;
        one_battle_with(
            &file,
            arena::read_arena(&file).unwrap(),
            game::Region::Asia, RegionSource::Detected,
            &data,
            fetch::Options::default(),
            false,
            None,
            None,
            Some(urgent),
            &[],
            &state,
            &data,
            &mut settle,
            move || {
                ticks += 1;
                ticks > 2
            },
            fetch::Clients::new().unwrap(),
            |_clients, _region, plan, _opts, tx, refresh| async move {
                for (i, need) in plan.need_stats.iter().enumerate() {
                    if *need {
                        let mut p = plan.players[i].clone();
                        p.status = fetch::Status::Unavailable;
                        p.error = Some("战绩服务连接失败：Vortex 超时".into());
                        p.transient = false;
                        drop(tx.send((i, fetch::Update::Stats(p), refresh)));
                    }
                }
            },
        )
        .await
        .unwrap();

        let _ = std::fs::remove_dir_all(&data);
        assert_eq!(mock.hits.load(Ordering::Relaxed), 0, "pve_premade battle must not send urgent requests");
    }

    /// Records each urgent request (when, whom) and answers it after `delay` with records for `ids` (lower-case name → id).
    struct EarlyUrgent {
        started: Instant,
        delay: Duration,
        ids: Vec<(&'static str, u64)>,
        calls: Mutex<Vec<(Duration, Vec<relay::UrgentPlayer>)>>,
    }

    impl UrgentSender for EarlyUrgent {
        fn can_send(&self) -> bool {
            true
        }

        fn send_urgent(&self, _region: game::Region, players: Vec<relay::UrgentPlayer>) -> std::pin::Pin<Box<dyn std::future::Future<Output = relay::UrgentOutcome> + Send + '_>> {
            Box::pin(async move {
                self.calls.lock().unwrap().push((self.started.elapsed(), players));
                tokio::time::sleep(self.delay).await;
                let record = serde_json::json!({"account": {"hidden": false, "pvp": {"battles": 500, "wins": 300, "damage": 30_000_000, "frags": 500, "survived": 200}, "solo": {"battles": 400, "wins": 240, "damage": 24_000_000, "frags": 400, "survived": 160}, "karma": null, "base_xp": null, "deep": null}, "ships": {"3248404240": {"battles": 500, "wins": 300, "damage": 30_000_000, "frags": 500, "survived": 200}}});
                let accounts: Vec<_> = self.ids.iter().map(|(_, id)| serde_json::json!({"id": id, "age": 0, "trusted": true, "data": record})).collect();
                let names: HashMap<_, _> = self.ids.iter().copied().collect();
                relay::UrgentOutcome::Answer(serde_json::from_value(serde_json::json!({"unsupported": false, "accounts": accounts, "names": names})).unwrap())
            })
        }
    }

    /// A battle against `enemies` with Ally1 cached; each enemy's own lookup ends after its delay, with stats
    /// (account `id`) or failed with `error`; Ally1's refresh is answered after `refresh_after` (never with None).
    /// Returns the last view and the time the win rate was first shown.
    async fn early_urgent_battle(tag: &str, enemies: &[(&'static str, Duration, Result<u64, &'static str>)], refresh_after: Option<Duration>, urgent: Arc<EarlyUrgent>, done: impl Fn(&serde_json::Value) -> bool + 'static) -> (serde_json::Value, Option<Duration>) {
        let data = std::env::temp_dir().join(format!("potato-radar-urgent-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("expected.json"), r#"{"data":{"3248404240":{"average_damage_dealt":50000.0,"average_frags":0.8,"win_rate":50.0}}}"#).unwrap();
        let file = data.join("tempArenaInfo.json");
        let vehicles: Vec<String> = enemies.iter().enumerate().map(|(i, (name, ..))| format!(r#"{{"id":{},"name":"{name}","relation":2,"shipId":3248404240}}"#, i + 2)).collect();
        std::fs::write(&file, format!(r#"{{"vehicles":[{{"id":1,"name":"Ally1","relation":0,"shipId":3248404240}},{}],"matchGroup":"pvp","dateTime":"18.12.2026 05:00:00"}}"#, vehicles.join(","))).unwrap();
        let fought = fetch::Combat { battles: 500, wins: 250, damage: 25_000_000, frags: 400, survived: 180 };
        let ally = fetch::RawPlayer { account_id: Some("1001".into()), status: fetch::Status::Ready, overall: fought, solo: fought, ..fetch::RawPlayer::new("Ally1") };
        let mut cache = cache::PlayerCache::load(Some(data.join("players.json")));
        let plan = cache.plan(game::Region::Asia, &["Ally1".into()], fetch::Options::default(), cache::KEEP_SECS);
        cache.store(game::Region::Asia, &plan, &[ally], fetch::Options::default(), true);
        cache.save().unwrap();

        let state = Arc::new(Mutex::new(Served::default()));
        let mut settle = Settle { settler: Settler::new(data.clone(), data.join("no-replays"), None), current: String::new(), state: state.clone(), learner: None };
        let (started, watch) = (urgent.started, state.clone());
        let shown = Arc::new(Mutex::new(None));
        let shown_at = shown.clone();
        let mut ticks = 0;
        let next = move || {
            ticks += 1;
            let view = watch.lock().unwrap().battle.as_ref().and_then(|b| serde_json::from_str::<serde_json::Value>(b).ok()).unwrap_or_default();
            done(&view) || ticks > 60
        };
        let enemies = enemies.to_vec();
        let fetcher = move |_clients, _region, plan: Arc<fetch::Plan>, _opts, tx: UnboundedSender<(usize, fetch::Update, bool)>, refresh| {
            let enemies = enemies.clone();
            async move {
                let mut lookups = tokio::task::JoinSet::new();
                for (i, p) in plan.players.iter().enumerate().filter(|(i, _)| plan.need_stats[*i]) {
                    let Some((_, wait, end)) = enemies.iter().find(|(n, ..)| *n == p.name).cloned().or_else(|| Some((p.name.as_str(), refresh_after?, Ok(1001)))) else { continue };
                    let (mut p, tx) = (p.clone(), tx.clone());
                    lookups.spawn(async move {
                        tokio::time::sleep(wait).await;
                        match end {
                            Ok(id) => (p.account_id, p.status) = (Some(id.to_string()), fetch::Status::Ready),
                            Err(e) => p.error = Some(e.into()),
                        }
                        drop(tx.send((i, fetch::Update::Stats(p), refresh)));
                    });
                }
                while lookups.join_next().await.is_some() {}
            }
        };
        // the win rate is shown once the view stops waiting for "stats" as a whole
        let poll = tokio::spawn({
            let state = state.clone();
            async move {
                loop {
                    let waiting = state.lock().unwrap().battle.as_ref().and_then(|b| serde_json::from_str::<serde_json::Value>(b).ok()).is_none_or(|v| v["pending"].as_array().is_some_and(|p| p.iter().any(|w| w == "stats")));
                    if !waiting {
                        *shown_at.lock().unwrap() = Some(started.elapsed());
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            }
        });
        one_battle_with(&file, arena::read_arena(&file).unwrap(), game::Region::Asia, RegionSource::Detected, &data, fetch::Options::default(), false, None, None, Some(urgent as Arc<dyn UrgentSender>), &[], &state, &data, &mut settle, next, fetch::Clients::new().unwrap(), fetcher).await.unwrap();
        poll.abort();
        let view = serde_json::from_str(state.lock().unwrap().battle.as_deref().unwrap()).unwrap();
        let _ = std::fs::remove_dir_all(&data);
        let at = *shown.lock().unwrap();
        (view, at)
    }

    fn enemy<'a>(view: &'a serde_json::Value, name: &str) -> &'a serde_json::Value {
        view["enemies"]["players"].as_array().unwrap().iter().find(|p| p["name"] == name).unwrap()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn urgent_goes_out_at_the_first_failure_for_everyone_still_missing_and_late_rows_win() {
        let urgent = Arc::new(EarlyUrgent { started: Instant::now(), delay: Duration::from_millis(300), ids: vec![("enemy1", 2001), ("enemy2", 2002), ("enemy3", 2003)], calls: Mutex::new(Vec::new()) });
        let enemies = [
            ("Enemy1", Duration::from_millis(100), Err("战绩服务返回 HTTP 502")),
            // still being looked up when the urgent request goes out: asked for as late
            ("Enemy2", Duration::from_secs(3), Ok(9002)),
            ("Enemy3", Duration::from_secs(3), Err("战绩服务连接失败：超时")),
        ];
        let started = urgent.started;
        // the refresh of the cached ally is over at once: nothing else keeps the battle's lookups open
        let (view, shown) = early_urgent_battle("early", &enemies, Some(Duration::ZERO), urgent.clone(), move |v| started.elapsed() > Duration::from_millis(3500) && enemy(v, "Enemy2")["account_id"] == "9002").await;
        let calls = urgent.calls.lock().unwrap();
        assert_eq!(calls.len(), 1, "one urgent request per battle: {calls:?}");
        assert!(calls[0].0 < Duration::from_secs(1), "sent at the first failure, not after the slow rows: {:?}", calls[0].0);
        let asked: Vec<(Option<&str>, &str)> = calls[0].1.iter().map(|u| (u.name.as_deref(), u.reason.as_str())).collect();
        assert_eq!(asked, vec![(Some("Enemy1"), "http_502"), (Some("Enemy2"), "timeout"), (Some("Enemy3"), "timeout")]);
        // the win rate did not wait for the slow rows: the answer filled them first
        assert!(shown.is_some_and(|t| t < Duration::from_secs(2)), "win rate shown at {shown:?}");
        // a late row with stats replaces what the answer filled; a late failure leaves it
        assert_eq!((enemy(&view, "Enemy1")["account_id"].as_str(), enemy(&view, "Enemy1")["status"].as_str()), (Some("2001"), Some("ready")));
        assert_eq!(enemy(&view, "Enemy2")["account_id"], "9002");
        assert_eq!((enemy(&view, "Enemy3")["account_id"].as_str(), enemy(&view, "Enemy3")["status"].as_str()), (Some("2003"), Some("ready")));
        assert!(view["enemies"]["players"].as_array().unwrap().iter().all(|p| p["pending"] == serde_json::json!([])), "{view}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn urgent_goes_out_ten_seconds_in_when_rows_are_still_missing() {
        let urgent = Arc::new(EarlyUrgent { started: Instant::now(), delay: Duration::ZERO, ids: vec![("enemy1", 2001)], calls: Mutex::new(Vec::new()) });
        let enemies = [("Enemy1", Duration::from_secs(30), Ok(9001))];
        let (view, _) = early_urgent_battle("due", &enemies, Some(Duration::ZERO), urgent.clone(), |v| enemy(v, "Enemy1")["status"] == "ready").await;
        let calls = urgent.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert!(calls[0].0 >= URGENT_AFTER && calls[0].0 < URGENT_AFTER + Duration::from_secs(3), "sent at {:?}", calls[0].0);
        assert_eq!((calls[0].1[0].name.as_deref(), calls[0].1[0].reason.as_str()), (Some("Enemy1"), "timeout"));
        assert_eq!(enemy(&view, "Enemy1")["account_id"], "2001");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_row_waiting_for_the_urgent_answer_does_not_hold_the_win_rate_up() {
        let urgent = Arc::new(EarlyUrgent { started: Instant::now(), delay: Duration::from_secs(3), ids: vec![("enemy1", 2001)], calls: Mutex::new(Vec::new()) });
        let enemies = [("Enemy1", Duration::from_millis(100), Err("战绩服务返回 HTTP 502"))];
        let held = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let saw = held.clone();
        // nothing else lands meanwhile (the refresh never answers): the view published when the lookups end must say it
        let (view, shown) = early_urgent_battle("held", &enemies, None, urgent, move |v| {
            if enemy(v, "Enemy1")["error"] == "服务器代查中" && enemy(v, "Enemy1")["pending"] == serde_json::json!(["stats", "urgent"]) {
                saw.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            enemy(v, "Enemy1")["status"] == "ready"
        })
        .await;
        assert!(held.load(std::sync::atomic::Ordering::Relaxed), "the row showed 服务器代查中 while the answer was out");
        assert!(shown.is_some_and(|t| t < Duration::from_millis(1500)), "win rate shown at {shown:?}");
        assert_eq!(enemy(&view, "Enemy1")["account_id"], "2001");
    }

    #[test]
    fn the_urgent_timer_goes_off_even_when_the_loop_looks_after_it_is_due() {
        let arena = arena::parse_arena_bytes(br#"{"vehicles":[{"id":1,"name":"A","relation":0,"shipId":1}],"matchGroup":"pvp"}"#).unwrap();
        struct Never;
        impl UrgentSender for Never {
            fn can_send(&self) -> bool {
                false
            }
            fn send_urgent(&self, _region: game::Region, _players: Vec<relay::UrgentPlayer>) -> std::pin::Pin<Box<dyn std::future::Future<Output = relay::UrgentOutcome> + Send + '_>> {
                Box::pin(async { relay::UrgentOutcome::Failed })
            }
        }
        let mut urgent = Urgent::new(Some(Arc::new(Never)), &arena);
        urgent.due = Instant::now() - Duration::from_secs(1);
        assert!(urgent.timed(), "a timer past due still goes off once");
        urgent.fired = true;
        assert!(!urgent.timed());
    }

    #[tokio::test]
    async fn the_urgent_request_goes_out_once_its_timer_has_gone_off_whatever_the_clock_says() {
        let arena = arena::parse_arena_bytes(br#"{"vehicles":[{"id":1,"name":"A","relation":0,"shipId":1}],"matchGroup":"pvp"}"#).unwrap();
        let sender = Arc::new(EarlyUrgent { started: Instant::now(), delay: Duration::ZERO, ids: vec![], calls: Mutex::new(Vec::new()) });
        let mut urgent = Urgent::new(Some(sender as Arc<dyn UrgentSender>), &arena);
        let mut players = vec![fetch::RawPlayer { account_id: Some("5".into()), pending: vec!["stats".into()], ..fetch::RawPlayer::new("A") }];
        assert!(urgent.send_when_due(&mut players, game::Region::Asia).is_none(), "still looked up, not due yet");
        urgent.fired = true;
        assert!(urgent.send_when_due(&mut players, game::Region::Asia).is_some());
    }

    #[tokio::test]
    async fn china_send_when_due_skips_name_only_missing_rows_and_keeps_sender() {
        let arena = arena::parse_arena_bytes(br#"{"vehicles":[{"id":1,"name":"Player_01","relation":0,"shipId":1},{"id":2,"name":"Player_02","relation":2,"shipId":1}],"matchGroup":"pvp"}"#).unwrap();
        let sender = Arc::new(EarlyUrgent { started: Instant::now(), delay: Duration::ZERO, ids: vec![], calls: Mutex::new(Vec::new()) });
        let mut urgent = Urgent::new(Some(sender.clone() as Arc<dyn UrgentSender>), &arena);

        let mut name_only = fetch::RawPlayer::new("Player_01");
        name_only.status = fetch::Status::Unavailable;
        name_only.error = Some("国服只能按录像里的账号编号查，名单还没读到".into());

        let mut not_found = fetch::RawPlayer::new("Player_02");
        not_found.status = fetch::Status::NotFound;

        let mut players = vec![name_only, not_found];
        assert!(urgent.send_when_due(&mut players, game::Region::Cn).is_none());
        assert!(sender.calls.lock().unwrap().is_empty(), "must not send urgent on CN when only name-only rows are missing");
        assert!(urgent.sender.is_some(), "sender must remain available when nothing was sent");

        // Once a positive-id player fails, only that positive-id player is sent.
        players[1].account_id = Some("7000000002".into());
        players[1].status = fetch::Status::Unavailable;
        players[1].error = Some("战绩服务连接失败：超时".into());
        let rx = urgent.send_when_due(&mut players, game::Region::Cn).expect("positive-id CN row triggers urgent");
        let _ = rx.await;
        let calls = sender.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].1.len(), 1);
        assert_eq!((calls[0].1[0].id, calls[0].1[0].name.as_deref()), (Some(7_000_000_002), None));
    }

    #[test]
    fn a_late_failure_under_an_urgent_answer_changes_nothing() {
        let arena = arena::parse_arena_bytes(br#"{"vehicles":[{"id":1,"name":"A","relation":0,"shipId":1}],"matchGroup":"pvp"}"#).unwrap();
        let mut urgent = Urgent::new(None, &arena);
        let mut players = vec![fetch::RawPlayer { account_id: Some("5".into()), status: fetch::Status::Ready, ..fetch::RawPlayer::new("A") }];
        (urgent.filled, urgent.in_flight) = (vec![0], vec![0]);
        let mut aged = vec![(0usize, 30)];
        let failed = fetch::RawPlayer { error: Some("超时".into()), ..fetch::RawPlayer::new("A") };
        assert!(!urgent.land(&mut players, 0, fetch::Update::Stats(failed), &mut aged));
        assert_eq!((players[0].status, urgent.in_flight.len(), aged.len()), (fetch::Status::Ready, 0, 1));
        let fresh = fetch::RawPlayer { account_id: Some("5".into()), status: fetch::Status::Ready, ..fetch::RawPlayer::new("A") };
        assert!(urgent.land(&mut players, 0, fetch::Update::Stats(fresh), &mut aged));
        assert!(aged.is_empty() && urgent.filled.is_empty(), "the row's own stats are fresh, not the answer's age");
    }

    #[test]
    fn the_lookups_are_not_over_while_a_row_the_urgent_answer_filled_is_still_looked_up() {
        let arena = arena::parse_arena_bytes(br#"{"vehicles":[{"id":1,"name":"A","relation":0,"shipId":1}],"matchGroup":"pvp"}"#).unwrap();
        let mut urgent = Urgent::new(None, &arena);
        let players = vec![fetch::RawPlayer { status: fetch::Status::Ready, ..fetch::RawPlayer::new("A") }];
        urgent.in_flight = vec![0];
        // the cache, the log and the upload wait for it: written once, not once per late row
        assert!(!urgent.lookups_over(&players));
        urgent.in_flight.clear();
        assert!(urgent.lookups_over(&players));
    }

    #[tokio::test]
    async fn urgent_in_event_battle_sends_only_failing_human_not_bots() {
        let _guard = UNRECORDED_LOG_LOCK.lock().await;
        struct RecordingUrgent {
            calls: Mutex<Vec<Vec<relay::UrgentPlayer>>>,
        }

        impl UrgentSender for RecordingUrgent {
            fn can_send(&self) -> bool {
                true
            }

            fn send_urgent(&self, _region: game::Region, players: Vec<relay::UrgentPlayer>) -> std::pin::Pin<Box<dyn std::future::Future<Output = relay::UrgentOutcome> + Send + '_>> {
                Box::pin(async move {
                    self.calls.lock().unwrap().push(players);
                    relay::UrgentOutcome::Failed
                })
            }
        }

        let data = std::env::temp_dir().join(format!("potato-radar-urgent-event-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("expected.json"), r#"{"data":{"3248404240":{"average_damage_dealt":50000.0,"average_frags":0.8,"win_rate":50.0}}}"#).unwrap();
        let file = data.join("tempArenaInfo.json");
        std::fs::write(&file, r#"{"vehicles":[{"id":1,"name":"Ally1","relation":0,"shipId":3248404240},{"id":2,"name":"IDS_BER_TR_1","relation":2,"shipId":3248404240},{"id":3,"name":"IDS_OP_CONVOY_FLAGSHIP","relation":2,"shipId":3248404240}],"matchGroup":"event","dateTime":"18.12.2026 04:00:00"}"#).unwrap();

        let mock = Arc::new(RecordingUrgent { calls: Mutex::new(Vec::new()) });
        let urgent: Arc<dyn UrgentSender> = mock.clone();
        let mock_chk = mock.clone();
        let asked_indices = Arc::new(Mutex::new(Vec::<usize>::new()));
        let asked_log = asked_indices.clone();
        let state = Arc::new(Mutex::new(Served::default()));
        let mut settle = Settle { settler: Settler::new(data.clone(), data.join("no-replays"), None), current: String::new(), state: state.clone(), learner: None };
        let mut ticks = 0usize;
        one_battle_with(
            &file,
            arena::read_arena(&file).unwrap(),
            game::Region::Asia, RegionSource::Detected,
            &data,
            fetch::Options::default(),
            false,
            None,
            None,
            Some(urgent),
            &[],
            &state,
            &data,
            &mut settle,
            move || {
                ticks += 1;
                !mock_chk.calls.lock().unwrap().is_empty() || ticks > 20
            },
            fetch::Clients::new().unwrap(),
            move |_clients, _region, plan, _opts, tx, refresh| {
                let asked_log = asked_log.clone();
                async move {
                    for (i, need) in plan.need_stats.iter().enumerate() {
                        if *need {
                            asked_log.lock().unwrap().push(i);
                            let mut p = plan.players[i].clone();
                            p.status = fetch::Status::Unavailable;
                            p.error = Some("战绩服务连接失败：Vortex 超时".into());
                            p.transient = false;
                            drop(tx.send((i, fetch::Update::Stats(p), refresh)));
                        }
                    }
                }
            },
        )
        .await
        .unwrap();

        let published: serde_json::Value = serde_json::from_str(state.lock().unwrap().battle.as_deref().unwrap()).unwrap();
        let _ = std::fs::remove_dir_all(&data);
        assert_eq!(*asked_indices.lock().unwrap(), vec![0], "fetch must only ask for the human seat");
        let enemies = published["enemies"]["players"].as_array().unwrap();
        assert_eq!(enemies.len(), 2);
        assert!(enemies.iter().all(|p| p["status"] == "bot"), "event bots must stay status=bot in published view: {enemies:?}");
        let calls = mock.calls.lock().unwrap();
        assert_eq!(calls.len(), 1, "event battle should send exactly one urgent request");
        assert_eq!(calls[0].len(), 1, "urgent request must include only the human player, got {:?}", calls[0]);
        assert_eq!(calls[0][0].id, None);
        assert_eq!(calls[0][0].name.as_deref(), Some("Ally1"));
    }

    #[tokio::test]
    async fn urgent_skipped_in_pve_case_and_tutorial_modes() {
        let _guard = UNRECORDED_LOG_LOCK.lock().await;
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct CountingUrgent {
            hits: AtomicUsize,
        }

        impl UrgentSender for CountingUrgent {
            fn can_send(&self) -> bool {
                true
            }

            fn send_urgent(&self, _region: game::Region, _players: Vec<relay::UrgentPlayer>) -> std::pin::Pin<Box<dyn std::future::Future<Output = relay::UrgentOutcome> + Send + '_>> {
                Box::pin(async move {
                    self.hits.fetch_add(1, Ordering::Relaxed);
                    relay::UrgentOutcome::Failed
                })
            }
        }

        for group in ["PVE", "pve_tutorial"] {
            let data = std::env::temp_dir().join(format!("potato-radar-urgent-case-{}-{}", group.to_ascii_lowercase(), std::process::id()));
            let _ = std::fs::remove_dir_all(&data);
            std::fs::create_dir_all(&data).unwrap();
            std::fs::write(data.join("expected.json"), r#"{"data":{"3248404240":{"average_damage_dealt":50000.0,"average_frags":0.8,"win_rate":50.0}}}"#).unwrap();
            let file = data.join("tempArenaInfo.json");
            std::fs::write(
                &file,
                format!(r#"{{"vehicles":[{{"id":1,"name":"Ally1","relation":0,"shipId":3248404240}},{{"id":2,"name":"IDS_BER_TR_1","relation":2,"shipId":3248404240}}],"matchGroup":"{group}","dateTime":"18.12.2026 04:00:00"}}"#),
            )
            .unwrap();

            let mock = Arc::new(CountingUrgent { hits: AtomicUsize::new(0) });
            let urgent: Arc<dyn UrgentSender> = mock.clone();
            let state = Arc::new(Mutex::new(Served::default()));
            let mut settle = Settle { settler: Settler::new(data.clone(), data.join("no-replays"), None), current: String::new(), state: state.clone(), learner: None };
            let mut ticks = 0usize;
            one_battle_with(
                &file,
                arena::read_arena(&file).unwrap(),
                game::Region::Asia, RegionSource::Detected,
                &data,
                fetch::Options::default(),
                false,
                None,
                None,
                Some(urgent),
                &[],
                &state,
                &data,
                &mut settle,
                move || {
                    ticks += 1;
                    ticks > 2
                },
                fetch::Clients::new().unwrap(),
                |_clients, _region, plan, _opts, tx, refresh| async move {
                    for (i, need) in plan.need_stats.iter().enumerate() {
                        if *need {
                            let mut p = plan.players[i].clone();
                            p.status = fetch::Status::Unavailable;
                            p.error = Some("战绩服务连接失败：Vortex 超时".into());
                            p.transient = false;
                            drop(tx.send((i, fetch::Update::Stats(p), refresh)));
                        }
                    }
                },
            )
            .await
            .unwrap();

            let _ = std::fs::remove_dir_all(&data);
            assert_eq!(mock.hits.load(Ordering::Relaxed), 0, "{group} battle must not send urgent requests");
        }
    }

    #[test]
    fn roster_ready_requires_non_empty_ids_and_all_non_bot_seats() {
        let ra = |human: Option<i64>, has_bot: bool| live::replay::RosterAccount { human, has_bot };
        let all_bots = arena::parse_arena_bytes(
            br#"{"vehicles":[{"id":1,"name":"IDS_BER_TR_1","relation":2,"shipId":1},{"id":2,"name":":Bot:","relation":2,"shipId":1}],"matchGroup":"event","playersPerTeam":12}"#,
        )
        .unwrap();
        assert!(!roster_ready(&all_bots, &HashMap::new()), "empty ids with zero non-bot seats must not be ready");
        // only bots' zeros in so far: the humans' entries may still be on their way
        let zeros = HashMap::from([("IDS_BER_TR_1".to_string(), ra(None, true)), (":Bot:".to_string(), ra(None, true))]);
        assert!(!roster_ready(&all_bots, &zeros), "bots' zeros alone must not make the roster ready");

        let arena = arena::parse_arena_bytes(
            br#"{"vehicles":[{"id":1,"name":"Player1","relation":0,"shipId":1},{"id":2,"name":"Player2","relation":1,"shipId":1},{"id":3,"name":"IDS_BER_TR_1","relation":2,"shipId":1},{"id":4,"name":"IDS_OP_CONVOY_FLAGSHIP","relation":2,"shipId":1},{"id":5,"name":":Bot:","relation":2,"shipId":1}],"matchGroup":"event","playersPerTeam":12}"#,
        )
        .unwrap();

        let partial = HashMap::from([
            ("Player1".to_string(), ra(Some(7_000_000_001), false)),
            ("IDS_BER_TR_1".to_string(), ra(None, true)),
            ("IDS_OP_CONVOY_FLAGSHIP".to_string(), ra(None, true)),
        ]);
        assert!(!roster_ready(&arena, &partial), "missing human seat must block readiness");

        let partial_with_spectator = HashMap::from([
            ("Player1".to_string(), ra(Some(7_000_000_001), false)),
            ("Spectator1".to_string(), ra(Some(7_000_000_099), false)),
            ("IDS_BER_TR_1".to_string(), ra(None, true)),
            ("IDS_OP_CONVOY_FLAGSHIP".to_string(), ra(None, true)),
        ]);
        assert!(!roster_ready(&arena, &partial_with_spectator), "spectator not in arena.vehicles must not satisfy a missing human");

        let complete = HashMap::from([
            ("Player1".to_string(), ra(Some(7_000_000_001), false)),
            ("Player2".to_string(), ra(Some(7_000_000_002), false)),
            ("IDS_BER_TR_1".to_string(), ra(None, true)),
            ("IDS_OP_CONVOY_FLAGSHIP".to_string(), ra(None, true)),
        ]);
        assert!(roster_ready(&arena, &complete));

        let complete_with_spectator = HashMap::from([
            ("Player1".to_string(), ra(Some(7_000_000_001), false)),
            ("Player2".to_string(), ra(Some(7_000_000_002), false)),
            ("Spectator1".to_string(), ra(Some(7_000_000_099), false)),
            ("IDS_BER_TR_1".to_string(), ra(None, true)),
            ("IDS_OP_CONVOY_FLAGSHIP".to_string(), ra(None, true)),
        ]);
        assert!(roster_ready(&arena, &complete_with_spectator));

        // Own seat sharing a bot's name: a bot's 0 plus another human's positive id must NOT make roster_ready true until own seat has a positive id.
        let shared_self_arena = arena::parse_arena_bytes(
            br#"{"vehicles":[{"id":1,"name":"IDS_BER_TR_1","relation":0,"shipId":1},{"id":2,"name":"Player2","relation":1,"shipId":1},{"id":3,"name":"IDS_BER_TR_1","relation":2,"shipId":1}],"matchGroup":"event","playersPerTeam":12}"#,
        )
        .unwrap();
        let bot_zero_only = HashMap::from([
            ("Player2".to_string(), ra(Some(7_000_000_002), false)),
            ("IDS_BER_TR_1".to_string(), ra(None, true)),
        ]);
        assert!(!roster_ready(&shared_self_arena, &bot_zero_only), "own seat must wait for positive human id even when same-named bot 0 arrived");
        let with_self_human = HashMap::from([
            ("Player2".to_string(), ra(Some(7_000_000_002), false)),
            ("IDS_BER_TR_1".to_string(), ra(Some(7_000_000_001), true)),
        ]);
        assert!(roster_ready(&shared_self_arena, &with_self_human));

        // A seat missed by bot_seat (e.g. a non-key bot name) whose roster entry is 0 does not block readiness.
        let missed_bot_arena = arena::parse_arena_bytes(
            br#"{"vehicles":[{"id":1,"name":"Player1","relation":0,"shipId":1},{"id":2,"name":"UnknownBot","relation":2,"shipId":1}],"matchGroup":"event","playersPerTeam":12}"#,
        )
        .unwrap();
        let missed_bot_ids = HashMap::from([
            ("Player1".to_string(), ra(Some(7_000_000_001), false)),
            ("UnknownBot".to_string(), ra(None, true)),
        ]);
        assert!(roster_ready(&missed_bot_arena, &missed_bot_ids));
    }

    #[test]
    fn urgent_land_clears_urgent_supplied_fields_when_own_lookup_replaces_row() {
        let arena = arena::parse_arena_bytes(br#"{"vehicles":[{"id":1,"name":"A","relation":0,"shipId":1}],"matchGroup":"pvp"}"#).unwrap();
        let mut urgent = Urgent::new(None, &arena);
        let recent = fetch::Recent { days: 7, battles: 10, win_rate: 55.0, avg_damage: 60_000.0, pr: Some(1500.0), ..Default::default() };
        let deep = radar_model_sys::DeepStats { has_pvp: true, pvp_battles: 500, ..Default::default() };
        let clan = radar_model_sys::PlayerClan { clan_id: Some(77), tag: Some("URG".into()), role: Some("commander".into()), joined_at: Some(100) };
        let mut players = vec![fetch::RawPlayer {
            account_id: Some("2002".into()),
            status: fetch::Status::Ready,
            overall: fetch::Combat { battles: 500, wins: 300, ..Default::default() },
            karma: Some(50),
            deep: Some(deep.clone()),
            clan: Some(clan.clone()),
            base_xp: Some(1234),
            recent: Some(recent.clone()),
            ..fetch::RawPlayer::new("A")
        }];
        (urgent.filled, urgent.in_flight) = (vec![0], vec![0]);
        let mut aged = vec![(0usize, 120)];

        // Own lookup returns via WG public API (karma/deep/clan/base_xp = None) with a different account_id or matching battles.
        let own = fetch::RawPlayer {
            account_id: Some("9002".into()),
            status: fetch::Status::Ready,
            overall: fetch::Combat { battles: 500, wins: 260, ..Default::default() },
            ..fetch::RawPlayer::new("A")
        };
        assert!(urgent.land(&mut players, 0, fetch::Update::Stats(own), &mut aged));
        assert_eq!(players[0].account_id.as_deref(), Some("9002"));
        assert!(players[0].karma.is_none());
        assert!(players[0].deep.is_none());
        assert!(players[0].clan.is_none());
        assert!(players[0].base_xp.is_none());
        assert!(players[0].recent.is_some());
        assert!(aged.is_empty() && urgent.filled.is_empty());
    }

    #[tokio::test]
    async fn urgent_send_when_due_waits_on_not_found_and_preserves_sender_while_window_closed() {
        use std::sync::atomic::{AtomicBool, Ordering};
        struct ToggleSender(Arc<AtomicBool>);
        impl UrgentSender for ToggleSender {
            fn can_send(&self) -> bool {
                self.0.load(Ordering::Relaxed)
            }
            fn send_urgent(&self, _region: game::Region, _players: Vec<relay::UrgentPlayer>) -> std::pin::Pin<Box<dyn std::future::Future<Output = relay::UrgentOutcome> + Send + '_>> {
                Box::pin(async { relay::UrgentOutcome::Failed })
            }
        }

        let arena = arena::parse_arena_bytes(br#"{"vehicles":[{"id":1,"name":"A","relation":0,"shipId":1},{"id":2,"name":"B","relation":2,"shipId":1}],"matchGroup":"pvp"}"#).unwrap();
        let can = Arc::new(AtomicBool::new(false));
        let mut urgent = Urgent::new(Some(Arc::new(ToggleSender(can.clone()))), &arena);

        // B5: A is NotFound while B is still looking up ("stats") -> does NOT fire early.
        let mut players = vec![
            fetch::RawPlayer { status: fetch::Status::NotFound, ..fetch::RawPlayer::new("A") },
            fetch::RawPlayer { account_id: Some("2".into()), pending: vec!["stats".into()], ..fetch::RawPlayer::new("B") },
        ];
        can.store(true, Ordering::Relaxed);
        assert!(urgent.send_when_due(&mut players, game::Region::Asia).is_none());
        assert!(urgent.sender.is_some());

        // B8: Once B finishes Ready (lookups_done) while window is temporarily closed, sender is NOT dropped!
        players[1].status = fetch::Status::Ready;
        players[1].pending.clear();
        can.store(false, Ordering::Relaxed);
        assert!(urgent.send_when_due(&mut players, game::Region::Asia).is_none());
        assert!(urgent.sender.is_some(), "temporary window block must not drop sender");

        // When window reopens, sender fires for A.
        can.store(true, Ordering::Relaxed);
        let rx = urgent.send_when_due(&mut players, game::Region::Asia);
        assert!(rx.is_some());
        assert_eq!(urgent.asked.len(), 1);
        assert_eq!(urgent.asked[0].1.name.as_deref(), Some("A"));

        // B8: finish_initial clears sender so main loop cannot fire later.
        let mut urgent2 = Urgent::new(Some(Arc::new(ToggleSender(can.clone()))), &arena);
        urgent2.finish_initial();
        assert!(urgent2.send_when_due(&mut players, game::Region::Asia).is_none());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn single_early_not_found_waits_for_healthy_lookups_or_timer() {
        let urgent = Arc::new(EarlyUrgent { started: Instant::now(), delay: Duration::ZERO, ids: vec![("enemy1", 2001)], calls: Mutex::new(Vec::new()) });
        let data = std::env::temp_dir().join(format!("potato-radar-b5-notfound-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("expected.json"), r#"{"data":{"3248404240":{"average_damage_dealt":50000.0,"average_frags":0.8,"win_rate":50.0}}}"#).unwrap();
        let file = data.join("tempArenaInfo.json");
        std::fs::write(&file, r#"{"vehicles":[{"id":1,"name":"Ally1","relation":0,"shipId":3248404240},{"id":2,"name":"Enemy1","relation":2,"shipId":3248404240},{"id":3,"name":"Enemy2","relation":2,"shipId":3248404240}],"matchGroup":"pvp","dateTime":"18.12.2026 05:00:00"}"#).unwrap();
        let fought = fetch::Combat { battles: 500, wins: 250, damage: 25_000_000, frags: 400, survived: 180 };
        let ally = fetch::RawPlayer { account_id: Some("1001".into()), status: fetch::Status::Ready, overall: fought, solo: fought, ..fetch::RawPlayer::new("Ally1") };
        let mut cache = cache::PlayerCache::load(Some(data.join("players.json")));
        let plan = cache.plan(game::Region::Asia, &["Ally1".into()], fetch::Options::default(), cache::KEEP_SECS);
        cache.store(game::Region::Asia, &plan, &[ally], fetch::Options::default(), true);
        cache.save().unwrap();

        let state = Arc::new(Mutex::new(Served::default()));
        let mut settle = Settle { settler: Settler::new(data.clone(), data.join("no-replays"), None), current: String::new(), state: state.clone(), learner: None };
        let mut ticks = 0usize;
        let state_chk = state.clone();
        one_battle_with(
            &file,
            arena::read_arena(&file).unwrap(),
            game::Region::Asia, RegionSource::Detected,
            &data,
            fetch::Options::default(),
            false,
            None,
            None,
            Some(urgent.clone() as Arc<dyn UrgentSender>),
            &[],
            &state,
            &data,
            &mut settle,
            move || {
                ticks += 1;
                let ready = state_chk.lock().unwrap().battle.as_ref().and_then(|b| serde_json::from_str::<serde_json::Value>(b).ok()).is_some_and(|v| enemy(&v, "Enemy1")["status"] == "ready" && enemy(&v, "Enemy2")["status"] == "ready");
                ready || ticks > 20
            },
            fetch::Clients::new().unwrap(),
            |_clients, _region, plan, _opts, tx, refresh| async move {
                let mut jobs = tokio::task::JoinSet::new();
                for (i, p) in plan.players.iter().enumerate().filter(|(i, _)| plan.need_stats[*i]) {
                    let (mut p, tx) = (p.clone(), tx.clone());
                    jobs.spawn(async move {
                        if p.name == "Enemy1" {
                            tokio::time::sleep(Duration::from_millis(50)).await;
                            p.status = fetch::Status::NotFound;
                            p.error = Some("该区服未找到匹配账号".into());
                        } else if p.name == "Enemy2" {
                            tokio::time::sleep(Duration::from_millis(600)).await;
                            p.account_id = Some("9002".into());
                            p.status = fetch::Status::Ready;
                        }
                        drop(tx.send((i, fetch::Update::Stats(p), refresh)));
                    });
                }
                while jobs.join_next().await.is_some() {}
            },
        )
        .await
        .unwrap();

        let calls = urgent.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert!(calls[0].0 >= Duration::from_millis(500), "must wait for healthy Enemy2 before sending urgent: {:?}", calls[0].0);
        assert_eq!(calls[0].1.len(), 1, "only NotFound Enemy1 should be sent: {:?}", calls[0].1);
        assert_eq!(calls[0].1[0].name.as_deref(), Some("Enemy1"));
        let _ = std::fs::remove_dir_all(&data);
    }

    async fn stand_in_relay(answers: Vec<(&'static str, &'static str, String)>) -> (std::net::SocketAddr, tokio::task::JoinHandle<Vec<(String, serde_json::Value)>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let total = answers.len();
        let mut by_path: HashMap<&'static str, std::collections::VecDeque<(&'static str, String)>> = HashMap::new();
        for (path, status, body) in answers {
            by_path.entry(path).or_default().push_back((status, body));
        }
        let srv = tokio::spawn(async move {
            let mut got = Vec::new();
            for _ in 0..total {
                let (mut s, _) = listener.accept().await.unwrap();
                let mut req = Vec::new();
                let mut buf = [0u8; 4096];
                let head_end = loop {
                    let n = s.read(&mut buf).await.unwrap();
                    assert!(n > 0, "unexpected EOF reading HTTP headers");
                    req.extend_from_slice(&buf[..n]);
                    if let Some(at) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                        break at + 4;
                    }
                };
                let head = String::from_utf8_lossy(&req[..head_end]).to_ascii_lowercase();
                let len: usize = head.lines().find_map(|l| l.strip_prefix("content-length:")).map_or(0, |v| v.trim().parse().unwrap());
                while req.len() < head_end + len {
                    let n = s.read(&mut buf).await.unwrap();
                    assert!(n > 0, "unexpected EOF reading HTTP body");
                    req.extend_from_slice(&buf[..n]);
                }
                let path = head.split_whitespace().nth(1).unwrap_or_default().to_string();
                let plain = if len > 0 { relay::gunzip_for_test(&req[head_end..head_end + len]).unwrap() } else { Vec::new() };
                let json = serde_json::from_slice(&plain).unwrap_or(serde_json::Value::Null);
                got.push((path.clone(), json));
                let (status, body) = by_path
                    .get_mut(path.as_str())
                    .and_then(std::collections::VecDeque::pop_front)
                    .unwrap_or_else(|| panic!("unexpected request to {path}"));
                let resp = format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                drop(s.write_all(resp.as_bytes()).await);
            }
            got
        });
        (addr, srv)
    }

    fn write_test_roster_files(data: &Path, entries: &[(i64, i64, &str)]) {
        let defs_dir = data.join("model").join("export").join("defs");
        std::fs::create_dir_all(&defs_dir).unwrap();
        let defs = serde_json::json!({
            "version": "15_11_0",
            "types": [],
            "entities": [],
            "hooks": {},
            "players": {
                "player": { "0": "id", "1": "accountDBID", "2": "name" },
                "bot": { "0": "id", "1": "accountDBID", "2": "name" },
                "observer": {}
            }
        });
        std::fs::write(defs_dir.join("15_11_0.json"), defs.to_string()).unwrap();

        let mut blob = vec![b'('];
        for (id, acc, name) in entries {
            blob.push(b'(');
            for (k, val_bytes) in [
                (0i64, format!("I{id}\n").into_bytes()),
                (1i64, format!("I{acc}\n").into_bytes()),
                (2i64, [vec![b'U', name.len() as u8], name.as_bytes().to_vec()].concat()),
            ] {
                blob.extend_from_slice(format!("I{k}\n").as_bytes());
                blob.extend_from_slice(&val_bytes);
                blob.push(0x86);
            }
            blob.push(b'l');
        }
        blob.push(b'l');
        blob.push(b'.');

        let mut payload = Vec::new();
        payload.extend_from_slice(&[0u8; 9]);
        for blk in [&[][..], blob.as_slice(), &[][..], &[][..]] {
            payload.extend_from_slice(&(blk.len() as u32).to_le_bytes());
            payload.extend_from_slice(blk);
        }
        let mut pkt = Vec::new();
        pkt.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        pkt.extend_from_slice(&0x1_001du32.to_le_bytes());
        pkt.extend_from_slice(&0f32.to_le_bytes());
        pkt.extend_from_slice(&payload);
        std::fs::write(data.join("temp.wowsreplay"), pkt).unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn shared_fresh_rows_are_excluded_from_early_urgent_and_verification_tasks_are_wired() {
        let data = std::env::temp_dir().join(format!("potato-radar-t3-t4-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("expected.json"), r#"{"data":{"3248404240":{"average_damage_dealt":50000.0,"average_frags":0.8,"win_rate":50.0}}}"#).unwrap();
        let file = data.join("tempArenaInfo.json");
        std::fs::write(
            &file,
            r#"{"clientVersionFromXml":"15,11,0,1","vehicles":[{"id":1,"name":"Ally1","relation":0,"shipId":3248404240},{"id":2,"name":"Enemy1","relation":2,"shipId":3248404240},{"id":3,"name":"Enemy2","relation":2,"shipId":3248404240}],"matchGroup":"pvp","dateTime":"18.12.2026 06:00:00"}"#,
        )
        .unwrap();
        // Asia ids: the roster keeps only ids of the battle's own realm
        write_test_roster_files(&data, &[(1, 2_000_001_001, "Ally1"), (2, 2_000_002_001, "Enemy1"), (3, 2_000_002_002, "Enemy2")]);
        let fought = fetch::Combat { battles: 500, wins: 250, damage: 25_000_000, frags: 400, survived: 180 };
        let ally = fetch::RawPlayer { account_id: Some("2000001001".into()), status: fetch::Status::Ready, overall: fought, solo: fought, ..fetch::RawPlayer::new("Ally1") };
        let mut cache = cache::PlayerCache::load(Some(data.join("players.json")));
        let plan = cache.plan(game::Region::Asia, &["Ally1".into()], fetch::Options::default(), cache::KEEP_SECS);
        cache.store(game::Region::Asia, &plan, &[ally], fetch::Options::default(), true);
        cache.save().unwrap();

        let fresh_stats = serde_json::json!({
            "account": {"hidden": false, "pvp": {"battles": 500, "wins": 300, "damage": 30_000_000, "frags": 500, "survived": 200}, "solo": {"battles": 400, "wins": 240, "damage": 24_000_000, "frags": 400, "survived": 160}, "karma": null, "base_xp": null, "deep": null},
            "ships": {"3248404240": {"battles": 500, "wins": 300, "damage": 30_000_000, "frags": 500, "survived": 200}}
        });
        let lookup_ans = serde_json::json!({
            "accounts": [{"id": 2_000_002_001_u64, "age": 30, "trusted": true, "data": fresh_stats}],
            "clans_of": [],
            "ladders": [],
            "ticket": null,
            "tasks": [
                {"id": 1, "region": "asia", "account": 3001, "what": "stats"},
                {"id": 2, "region": "eu", "account": 3002, "what": "stats"},
                {"id": 3, "region": "asia", "account": 3003, "what": "clan"}
            ]
        })
        .to_string();
        let urgent_ans = serde_json::json!({
            "unsupported": false,
            "accounts": [{"id": 2_000_002_002_u64, "age": 0, "trusted": true, "data": fresh_stats}],
            "names": {}
        })
        .to_string();
        let (addr, srv) = stand_in_relay(vec![
            ("/v1/lookup", "200 OK", lookup_ans),
            ("/v1/report", "204 No Content", String::new()),
            ("/v1/report", "204 No Content", String::new()),
            ("/v1/urgent", "200 OK", urgent_ans),
        ])
        .await;
        std::fs::write(data.join(relay::PLACE_FILE), serde_json::json!({"urls": [format!("http://{addr}")], "ca": "", "issued": 1, "public": false}).to_string()).unwrap();
        std::fs::write(data.join("relay-key.txt"), "1.secret\n").unwrap();
        let relay = Arc::new(Relay::new_plain_for_test(&data).unwrap());
        relay.warm().await;

        let mut clients = fetch::Clients::new().unwrap();
        let vortex_urls = Arc::new(Mutex::new(Vec::<String>::new()));
        let v_log = vortex_urls.clone();
        clients.vortex.answer = Some(Arc::new(move |url: &str| {
            v_log.lock().unwrap().push(url.to_string());
            let id = url.trim_end_matches('/').rsplit('/').find(|s| s.parse::<u64>().is_ok()).unwrap().to_string();
            // Delay verification lookups so /v1/urgent races ahead of /v1/report (TEST-2).
            (Duration::from_millis(50), Some(serde_json::json!({"status": "ok", "data": {id: {"statistics": {"pvp": {"battles_count": 10, "wins": 5}}}, "clan_id": 77}})))
        }));

        let fetch_asked = Arc::new(Mutex::new(Vec::<String>::new()));
        let f_log = fetch_asked.clone();
        let state = Arc::new(Mutex::new(Served::default()));
        let mut settle = Settle { settler: Settler::new(data.clone(), data.join("no-replays"), None), current: String::new(), state: state.clone(), learner: None };
        let mut ticks = 0usize;
        let state_chk = state.clone();
        let urgent: Arc<dyn UrgentSender> = relay.clone();
        one_battle_with(
            &file,
            arena::read_arena(&file).unwrap(),
            game::Region::Asia, RegionSource::Detected,
            &data,
            fetch::Options::default(),
            false,
            None,
            Some(&relay),
            Some(urgent),
            &[],
            &state,
            &data,
            &mut settle,
            move || {
                ticks += 1;
                let ready = state_chk.lock().unwrap().battle.as_ref().and_then(|b| serde_json::from_str::<serde_json::Value>(b).ok()).is_some_and(|v| enemy(&v, "Enemy2")["status"] == "ready");
                (ready && ticks > 4) || ticks > 30
            },
            clients,
            move |_clients, _region, plan, _opts, tx, refresh| {
                let f_log = f_log.clone();
                async move {
                    for (i, p) in plan.players.iter().enumerate().filter(|(i, _)| plan.need_stats[*i]) {
                        if !refresh {
                            f_log.lock().unwrap().push(p.name.clone());
                        }
                        let mut p = p.clone();
                        if refresh {
                            p.status = fetch::Status::Ready;
                        } else {
                            p.status = fetch::Status::Unavailable;
                            p.error = Some("战绩服务连接失败：超时".into());
                        }
                        drop(tx.send((i, fetch::Update::Stats(p), refresh)));
                    }
                }
            },
        )
        .await
        .unwrap();

        let got = tokio::time::timeout(Duration::from_secs(10), srv).await.expect("stand-in relay timed out").unwrap();
        let _ = std::fs::remove_dir_all(&data);

        // T3: shared.fresh Enemy1 was neither fetched normally nor included in POST /v1/urgent.
        assert!(!fetch_asked.lock().unwrap().contains(&"Enemy1".to_string()));
        let urgent_req = got.iter().find(|(p, _)| p == "/v1/urgent").expect("/v1/urgent sent");
        let urgent_ids: Vec<Option<u64>> = urgent_req.1["players"].as_array().unwrap().iter().map(|p| p["id"].as_u64()).collect();
        assert_eq!(urgent_ids, vec![Some(2_000_002_002)], "shared.fresh Enemy1 (2000002001) must be excluded from urgent");

        // T4: /v1/lookup asked most_tasks == MOST_TASKS, check ran only the 2 Asia tasks via clients.vortex and reported them.
        let lookup_req = got.iter().find(|(p, _)| p == "/v1/lookup").unwrap();
        assert_eq!(lookup_req.1["most_tasks"], u64::from(relay::MOST_TASKS));
        let v_urls = vortex_urls.lock().unwrap().clone();
        assert_eq!(v_urls.len(), 2);
        assert!(v_urls[0].ends_with("3001/") && v_urls[1].ends_with("3003/clans/"), "{v_urls:?}");
        let reports: Vec<u64> = got.iter().filter(|(p, _)| p == "/v1/report").map(|(_, b)| b["task"].as_u64().unwrap()).collect();
        assert_eq!(reports, vec![1, 3]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn fast_own_lookup_before_urgent_and_late_replacement_persist_age_zero_and_log() {
        struct AgedUrgent;
        impl UrgentSender for AgedUrgent {
            fn can_send(&self) -> bool {
                true
            }
            fn send_urgent(&self, _region: game::Region, _players: Vec<relay::UrgentPlayer>) -> std::pin::Pin<Box<dyn std::future::Future<Output = relay::UrgentOutcome> + Send + '_>> {
                Box::pin(async move {
                    tokio::time::sleep(Duration::from_millis(600)).await;
                    let record = serde_json::json!({"account": {"hidden": false, "pvp": {"battles": 500, "wins": 300, "damage": 30_000_000, "frags": 500, "survived": 200}, "solo": {"battles": 400, "wins": 240, "damage": 24_000_000, "frags": 400, "survived": 160}, "karma": 50, "base_xp": null, "deep": null}, "ships": {"3248404240": {"battles": 500, "wins": 300, "damage": 30_000_000, "frags": 500, "survived": 200}}});
                    let ids = [("enemy1", 2001u64), ("enemy2", 2002), ("enemy3", 2003)];
                    let accounts: Vec<_> = ids.iter().map(|(_, id)| serde_json::json!({"id": id, "age": 600, "trusted": true, "data": record})).collect();
                    let names: HashMap<_, _> = ids.iter().copied().collect();
                    relay::UrgentOutcome::Answer(serde_json::from_value(serde_json::json!({"unsupported": false, "accounts": accounts, "names": names})).unwrap())
                })
            }
        }

        let urgent = Arc::new(AgedUrgent);
        let data = std::env::temp_dir().join(format!("potato-radar-t5-persist-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("expected.json"), r#"{"data":{"3248404240":{"average_damage_dealt":50000.0,"average_frags":0.8,"win_rate":50.0}}}"#).unwrap();
        let file = data.join("tempArenaInfo.json");
        std::fs::write(&file, r#"{"vehicles":[{"id":1,"name":"Ally1","relation":0,"shipId":3248404240},{"id":2,"name":"Enemy1","relation":2,"shipId":3248404240},{"id":3,"name":"Enemy2","relation":2,"shipId":3248404240},{"id":4,"name":"Enemy3","relation":2,"shipId":3248404240}],"matchGroup":"pvp","dateTime":"18.12.2026 07:00:00"}"#).unwrap();
        let opts = fetch::Options { karma: true, ..Default::default() };
        let fought = fetch::Combat { battles: 500, wins: 250, damage: 25_000_000, frags: 400, survived: 180 };
        let ally = fetch::RawPlayer { account_id: Some("1001".into()), status: fetch::Status::Ready, overall: fought, solo: fought, karma: Some(1), ..fetch::RawPlayer::new("Ally1") };
        let mut cache = cache::PlayerCache::load(Some(data.join("players.json")));
        let plan = cache.plan(game::Region::Asia, &["Ally1".into()], opts, cache::KEEP_SECS);
        cache.store(game::Region::Asia, &plan, &[ally], opts, true);
        cache.save().unwrap();

        let state = Arc::new(Mutex::new(Served::default()));
        let mut settle = Settle { settler: Settler::new(data.clone(), data.join("no-replays"), None), current: String::new(), state: state.clone(), learner: None };
        let mut ticks = 0usize;
        let state_chk = state.clone();
        one_battle_with(
            &file,
            arena::read_arena(&file).unwrap(),
            game::Region::Asia, RegionSource::Detected,
            &data,
            opts,
            false,
            None,
            None,
            Some(urgent),
            &[],
            &state,
            &data,
            &mut settle,
            move || {
                ticks += 1;
                let done = state_chk.lock().unwrap().battle.as_ref().and_then(|b| serde_json::from_str::<serde_json::Value>(b).ok()).is_some_and(|v| enemy(&v, "Enemy1")["status"] == "ready" && enemy(&v, "Enemy3")["account_id"] == "9003");
                (done && ticks > 6) || ticks > 40
            },
            fetch::Clients::new().unwrap(),
            |_clients, _region, plan, _opts, tx, refresh| async move {
                let mut jobs = tokio::task::JoinSet::new();
                for (i, p) in plan.players.iter().enumerate().filter(|(i, _)| plan.need_stats[*i]) {
                    let (mut p, tx) = (p.clone(), tx.clone());
                    jobs.spawn(async move {
                        if p.name == "Enemy1" {
                            tokio::time::sleep(Duration::from_millis(20)).await;
                            p.status = fetch::Status::Unavailable;
                            p.error = Some("战绩服务返回 HTTP 502".into());
                        } else if p.name == "Enemy2" {
                            // Succeeds BEFORE urgent_rx returns at ~620ms -> urgent answer (2002) must NOT overwrite 9002.
                            tokio::time::sleep(Duration::from_millis(120)).await;
                            p.account_id = Some("9002".into());
                            p.overall.battles = 777;
                            p.status = fetch::Status::Ready;
                        } else if p.name == "Enemy3" {
                            // Succeeds AFTER urgent_rx returns -> replaces urgent fill (2003, age 600, karma 50) with own lookup's stats and age 0.
                            tokio::time::sleep(Duration::from_millis(1500)).await;
                            p.account_id = Some("9003".into());
                            p.overall.battles = 888;
                            p.status = fetch::Status::Ready;
                        } else {
                            p.status = fetch::Status::Ready;
                        }
                        drop(tx.send((i, fetch::Update::Stats(p), refresh)));
                    });
                }
                while jobs.join_next().await.is_some() {}
            },
        )
        .await
        .unwrap();

        let view: serde_json::Value = serde_json::from_str(state.lock().unwrap().battle.as_deref().unwrap()).unwrap();
        assert_eq!((enemy(&view, "Enemy1")["account_id"].as_str(), enemy(&view, "Enemy1")["status"].as_str()), (Some("2001"), Some("ready")));
        assert_eq!((enemy(&view, "Enemy2")["account_id"].as_str(), enemy(&view, "Enemy2")["overall"]["battles"].as_u64()), (Some("9002"), Some(777)));
        assert_eq!((enemy(&view, "Enemy3")["account_id"].as_str(), enemy(&view, "Enemy3")["overall"]["battles"].as_u64()), (Some("9003"), Some(888)));
        assert!(enemy(&view, "Enemy3")["karma"].is_null());

        // players.json and live-log must persist Enemy1 backdated by 600s, and Enemy2/Enemy3 with fresh age (~0s).
        let now_unix = SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        let players_json: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(data.join("players.json")).unwrap()).unwrap();
        let e1 = &players_json["asia:enemy1"];
        assert_eq!(e1["player"]["account_id"], "2001", "{e1}");
        assert!(now_unix.saturating_sub(e1["at"].as_u64().unwrap()) >= 500, "urgent-only Enemy1 must be backdated by age 600: {e1}");
        for (key, id, battles) in [("asia:enemy2", "9002", 777u64), ("asia:enemy3", "9003", 888u64)] {
            let entry = &players_json[key];
            assert_eq!(entry["player"]["account_id"], id, "{entry}");
            assert_eq!(entry["player"]["overall"]["battles"], battles, "{entry}");
            assert!(entry["player"]["karma"].is_null(), "{key} must not retain urgent karma: {entry}");
            let age = now_unix.saturating_sub(entry["at"].as_u64().unwrap());
            assert!(age <= 10, "{key} expected fresh age near 0, got {age}s");
        }
        let log_line: serde_json::Value = serde_json::from_str(std::fs::read_to_string(data.join("20261218_070000.jsonl")).unwrap().lines().next().unwrap()).unwrap();
        assert_eq!(enemy(&log_line["battle"], "Enemy3")["account_id"], "9003");
        assert_eq!(enemy(&log_line["battle"], "Enemy3")["overall"]["battles"], 888);

        let _ = std::fs::remove_dir_all(&data);
    }

    fn ids<const N: usize>(entries: [(String, i64); N]) -> HashMap<String, Roster> {
        entries.into_iter().map(|(n, id)| (n, Roster { human: (id > 0).then_some(id), has_bot: id <= 0 })).collect()
    }

    fn arena_of(vehicles: &[arena::Vehicle]) -> arena::Arena {
        let v: Vec<_> = vehicles.iter().map(|v| serde_json::json!({"id": v.id, "name": v.name, "relation": v.relation, "shipId": 1})).collect();
        arena::parse_arena_bytes(serde_json::json!({"vehicles": v, "matchGroup": "pvp"}).to_string().as_bytes()).unwrap()
    }

    fn vehicle(name: &str, relation: i64) -> arena::Vehicle {
        arena::Vehicle { id: 1, name: name.into(), relation, ship_id: "1".into() }
    }

    #[test]
    fn stale_roster_names_not_in_arena_leave_region_unchanged() {
        use game::Region::*;
        let vehicles = vec![
            vehicle("me", 0),
            vehicle("ally1", 1),
            vehicle("enemy1", 2),
            vehicle(":Bot", 1),
        ];
        let stale = ids([
            ("stale_a".into(), 676_290_577),
            ("stale_b".into(), 500_000_001),
            ("stale_c".into(), 500_000_002),
        ]);
        assert_eq!(region_from_roster(Asia, RegionSource::Guessed, &vehicles, &stale), Asia);
        let bot_only = ids([(":Bot".into(), 676_290_577)]);
        assert_eq!(region_from_roster(Asia, RegionSource::Guessed, &vehicles, &bot_only), Asia);
    }

    #[test]
    fn enemies_are_ignored_in_roster_region_vote() {
        use game::Region::*;
        let vehicles = vec![
            vehicle("me", 0),
            vehicle("ally1", 1),
            vehicle("e1", 2),
            vehicle("e2", 2),
            vehicle("e3", 2),
            vehicle("e4", 2),
        ];
        // Allies (self + ally1) are NA, more enemies are EU -> NA
        let allies_na = ids([
            ("me".into(), 1_500_000_000),
            ("ally1".into(), 1_500_000_001),
            ("e1".into(), 676_290_577),
            ("e2".into(), 500_000_001),
            ("e3".into(), 500_000_002),
            ("e4".into(), 500_000_003),
        ]);
        assert_eq!(region_from_roster(Asia, RegionSource::Guessed, &vehicles, &allies_na), Na);
        // Allies tie (1 NA vs 1 EU) -> no majority -> passed Asia even though enemies are EU
        let allies_tie = ids([
            ("me".into(), 1_500_000_000),
            ("ally1".into(), 676_290_577),
            ("e1".into(), 500_000_001),
            ("e2".into(), 500_000_002),
            ("e3".into(), 500_000_003),
            ("e4".into(), 500_000_004),
        ]);
        assert_eq!(region_from_roster(Asia, RegionSource::Guessed, &vehicles, &allies_tie), Asia);
        // Enemies only -> passed Asia
        let enemies_only = ids([
            ("e1".into(), 676_290_577),
            ("e2".into(), 500_000_001),
            ("e3".into(), 500_000_002),
        ]);
        assert_eq!(region_from_roster(Asia, RegionSource::Guessed, &vehicles, &enemies_only), Asia);
    }

    #[test]
    fn roster_majority_overrides_region_unless_forced() {
        use game::Region::*;
        let vehicles = vec![
            vehicle("me", 0),
            vehicle("a1", 1),
            vehicle("a2", 1),
            vehicle("a3", 1),
            vehicle("a4", 1),
        ];
        let eu_majority = ids([
            ("me".into(), 676_290_577),
            ("a1".into(), 500_000_001),
            ("a2".into(), 2_031_646_775),
        ]);
        assert_eq!(region_from_roster(Asia, RegionSource::Guessed, &vehicles, &eu_majority), Eu);
        assert_eq!(region_from_roster(Asia, RegionSource::Forced, &vehicles, &eu_majority), Asia);
        assert_eq!(region_from_roster(Asia, RegionSource::Detected, &vehicles, &eu_majority), Asia);
        assert_eq!(region_from_roster(Asia, RegionSource::Guessed, &vehicles, &HashMap::new()), Asia);
        let non_positive = ids([
            ("me".into(), 0),
            ("a1".into(), -1),
            ("a2".into(), -1_000_001),
        ]);
        assert_eq!(region_from_roster(Asia, RegionSource::Guessed, &vehicles, &non_positive), Asia);
        let tie = ids([
            ("me".into(), 676_290_577),
            ("a1".into(), 2_031_646_775),
        ]);
        assert_eq!(region_from_roster(Asia, RegionSource::Guessed, &vehicles, &tie), Asia);
        let plurality_not_majority = ids([
            ("me".into(), 676_290_577),
            ("a1".into(), 500_000_001),
            ("a2".into(), 2_031_646_775),
            ("a3".into(), 1_500_000_000),
        ]);
        assert_eq!(region_from_roster(Asia, RegionSource::Guessed, &vehicles, &plurality_not_majority), Asia);
        let non_positive_excluded = ids([
            ("me".into(), 0),
            ("a1".into(), -1),
            ("a2".into(), -2),
            ("a3".into(), 676_290_577),
            ("a4".into(), 500_000_001),
        ]);
        assert_eq!(region_from_roster(Asia, RegionSource::Guessed, &vehicles, &non_positive_excluded), Eu);
        let two_cn = ids([
            ("me".into(), 7_000_000_001),
            ("a1".into(), 7_000_000_002),
        ]);
        assert_eq!(region_from_roster(Asia, RegionSource::Guessed, &vehicles, &two_cn), Cn);
    }

    #[test]
    fn audit_u18_9_stale_roster_never_flips_detected_realm() {
        use game::Region::*;
        let vehicles = vec![
            vehicle("me", 0),
            vehicle("ally1", 1),
            vehicle("enemy1", 2),
            vehicle("enemy2", 2),
        ];
        let stale = ids([
            ("me".into(), 676_290_577),
            ("old_eu_1".into(), 500_000_001),
            ("old_cn_1".into(), 7_000_000_001),
        ]);
        let (region, kept, _) = resolve_roster(Asia, RegionSource::Detected, &vehicles, stale);
        assert_eq!(region, Asia);
        assert!(kept.is_empty(), "stale roster with cross-realm ids must yield no kept ids: {kept:?}");

        let matched_eu = ids([
            ("me".into(), 676_290_577),
            ("ally1".into(), 500_000_001),
        ]);
        let (region, kept, dropped) = resolve_roster(Asia, RegionSource::Detected, &vehicles, matched_eu);
        assert_eq!(region, Asia);
        assert!(kept.is_empty(), "cross-realm ids must be dropped on Detected realm: {kept:?}");
        assert_eq!(dropped, 2);
    }

    #[test]
    fn detected_and_forced_realms_keep_only_same_realm_ids() {
        use game::Region::*;
        let vehicles = vec![vehicle("me", 0), vehicle("ally1", 1), vehicle("enemy1", 2)];
        let mixed = ids([
            ("me".into(), 2_031_646_775),
            ("ally1".into(), 676_290_577),
            ("enemy1".into(), 7_000_000_001),
        ]);
        for source in [RegionSource::Detected, RegionSource::Forced] {
            let (region, kept, dropped) = resolve_roster(Asia, source, &vehicles, mixed.clone());
            assert_eq!(region, Asia);
            assert_eq!(kept, ids([("me".into(), 2_031_646_775)]));
            assert_eq!(dropped, 2);
        }
    }

    #[test]
    fn roster_with_under_half_matching_names_is_discarded() {
        let vehicles = vec![
            vehicle("me", 0),
            vehicle("a1", 1),
            vehicle("e1", 2),
            vehicle(":Bot", 2),
        ];
        let one_of_three = ids([
            ("me".into(), 2_031_646_775),
            ("stale1".into(), 2_031_646_776),
            ("stale2".into(), 2_031_646_777),
        ]);
        assert!(filter_battle_roster(&vehicles, one_of_three).is_empty());

        let two_of_five = ids([
            ("me".into(), 2_031_646_775),
            ("a1".into(), 2_031_646_776),
            ("stale1".into(), 2_031_646_777),
            ("stale2".into(), 2_031_646_778),
            ("stale3".into(), 2_031_646_779),
        ]);
        assert!(filter_battle_roster(&vehicles, two_of_five).is_empty());

        let two_of_four = ids([
            ("me".into(), 2_031_646_775),
            ("a1".into(), 2_031_646_776),
            ("stale1".into(), 2_031_646_777),
            ("stale2".into(), 2_031_646_778),
        ]);
        let kept = filter_battle_roster(&vehicles, two_of_four);
        assert_eq!(kept.len(), 2);
        assert!(kept.contains_key("me") && kept.contains_key("a1"));

        let with_bot = ids([("me".into(), 2_031_646_775), (":Bot".into(), 1)]);
        let kept = filter_battle_roster(&vehicles, with_bot);
        assert_eq!(kept, ids([("me".into(), 2_031_646_775)]));
    }

    /// The roster's bot entries do not count toward "fewer than half are this battle's": a co-op battle of one human
    /// and eleven bots keeps the human's id.
    #[test]
    fn bot_entries_do_not_make_a_roster_stale() {
        let mut vehicles = vec![vehicle("me", 0)];
        let mut roster = vec![("me".to_string(), Roster { human: Some(2_031_646_775), has_bot: false })];
        for i in 0..11 {
            let name = format!(":Bot{i}:");
            vehicles.push(vehicle(&name, if i < 5 { 1 } else { 2 }));
            roster.push((name, Roster { human: None, has_bot: true }));
        }
        let kept = filter_battle_roster(&vehicles, roster.into_iter().collect());
        assert_eq!(kept.get("me"), Some(&Roster { human: Some(2_031_646_775), has_bot: false }));
        assert_eq!(kept.len(), 12, "bot entries of this battle's seats stay: {kept:?}");
    }

    #[test]
    fn stale_replay_mtime_older_than_arena_by_over_two_seconds_is_ignored() {
        let t = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        assert!(!replay_is_fresh(t, t - Duration::from_secs(3)));
        assert!(replay_is_fresh(t, t - Duration::from_secs(2)));
        assert!(replay_is_fresh(t, t - Duration::from_secs(1)));
        assert!(replay_is_fresh(t, t + Duration::from_secs(5)));
    }

    #[test]
    fn guessed_vote_requires_at_least_two_own_side_voters() {
        use game::Region::*;
        let vehicles = vec![
            vehicle("me", 0),
            vehicle("a1", 1),
            vehicle("a2", 1),
            vehicle("e1", 2),
            vehicle("e2", 2),
        ];
        let one_voter = ids([("me".into(), 676_290_577)]);
        assert_eq!(region_from_roster(Asia, RegionSource::Guessed, &vehicles, &one_voter), Asia);
        let (region, kept, dropped) = resolve_roster(Asia, RegionSource::Guessed, &vehicles, one_voter);
        assert_eq!(region, Asia);
        assert!(kept.is_empty());
        assert_eq!(dropped, 1);

        let one_own_two_enemies = ids([
            ("me".into(), 676_290_577),
            ("e1".into(), 500_000_001),
            ("e2".into(), 500_000_002),
        ]);
        assert_eq!(region_from_roster(Asia, RegionSource::Guessed, &vehicles, &one_own_two_enemies), Asia);

        let two_own = ids([
            ("me".into(), 676_290_577),
            ("a1".into(), 500_000_001),
        ]);
        assert_eq!(region_from_roster(Asia, RegionSource::Guessed, &vehicles, &two_own), Eu);
    }

    #[test]
    fn roster_completeness_counts_only_this_battles_humans() {
        let vehicles = vec![vehicle("me", 0), vehicle("a1", 1), vehicle(":Bot", 2)];
        assert!(!roster_ready(&arena_of(&vehicles), &ids([("me".into(), 1), ("observer".into(), 2)])));
        assert!(!roster_ready(&arena_of(&vehicles), &ids([("me".into(), 1), (":Bot".into(), 2)])));
        assert!(roster_ready(&arena_of(&vehicles), &ids([("me".into(), 1), ("a1".into(), 2)])));
        assert!(roster_ready(&arena_of(&vehicles), &ids([("me".into(), 1), ("a1".into(), 2), ("observer".into(), 3)])));
    }

    #[test]
    fn guessed_initial_roster_read_waits_until_two_own_side_voters() {
        use game::Region::*;
        assert_eq!(initial_roster_wait(Asia, RegionSource::Guessed), RosterWait::Vote);
        assert_eq!(initial_roster_wait(Asia, RegionSource::Detected), RosterWait::None);
        assert_eq!(initial_roster_wait(Asia, RegionSource::Forced), RosterWait::None);
        assert_eq!(initial_roster_wait(Cn, RegionSource::Detected), RosterWait::Complete);
        assert_eq!(initial_roster_wait(Cn, RegionSource::Guessed), RosterWait::Complete);

        let vehicles = vec![
            vehicle("me", 0),
            vehicle("a1", 1),
            vehicle("a2", 1),
            vehicle("e1", 2),
            vehicle("e2", 2),
        ];
        assert!(!roster_wait_done(RosterWait::Vote, &arena_of(&vehicles), &HashMap::new()));
        assert!(!roster_wait_done(RosterWait::Vote, &arena_of(&vehicles), &ids([("me".into(), 676_290_577), ("e1".into(), 500_000_001), ("e2".into(), 500_000_002)])));
        assert!(roster_wait_done(RosterWait::Vote, &arena_of(&vehicles), &ids([("me".into(), 676_290_577), ("a1".into(), 500_000_001)])));

        let solo_arena = vec![vehicle("me", 0), vehicle(":Bot", 2)];
        assert!(roster_wait_done(RosterWait::Vote, &arena_of(&solo_arena), &ids([("me".into(), 676_290_577)])));

        let three_humans = vec![vehicle("me", 0), vehicle("a1", 1), vehicle("e1", 2)];
        assert!(!roster_wait_done(RosterWait::Complete, &arena_of(&three_humans), &ids([("me".into(), 1), ("a1".into(), 2)])));
        assert!(roster_wait_done(RosterWait::Complete, &arena_of(&three_humans), &ids([("me".into(), 1), ("a1".into(), 2), ("e1".into(), 3)])));
    }

    struct CleanDir(std::path::PathBuf);
    impl Drop for CleanDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn minimal_roster_defs(version: &str) -> String {
        serde_json::json!({
            "version": version,
            "types": [{"k": "blob"}],
            "entities": [{
                "name": "Avatar",
                "client": [],
                "internal": [],
                "base": [],
                "methods": [{
                    "name": "onArenaStateReceived",
                    "header": 0,
                    "args": [[null, 0], [null, 0], [null, 0]]
                }]
            }],
            "hooks": {"onArenaStateReceived": [0, 1, 2]},
            "players": {
                "player": {"0": "id", "1": "name", "2": "accountDBID", "3": "teamId", "4": "avatarId", "5": "shipParamsId"},
                "bot": {"0": "id", "1": "name", "2": "accountDBID"},
                "observer": {"0": "id", "1": "name", "2": "accountDBID"}
            }
        })
        .to_string()
    }

    fn roster_pickle(entries: &[(i64, &str, i64)]) -> Vec<u8> {
        let mut b = vec![b'('];
        for &(id, name, acc) in entries {
            b.push(b'(');
            b.extend_from_slice(format!("I0\nI{id}\n").as_bytes());
            b.push(0x86);
            b.extend_from_slice(b"I1\nU");
            b.push(name.len() as u8);
            b.extend_from_slice(name.as_bytes());
            b.push(0x86);
            b.extend_from_slice(format!("I2\nI{acc}\n").as_bytes());
            b.push(0x86);
            for (key, value) in [(3, 0), (4, id), (5, id)] {
                b.extend_from_slice(format!("I{key}\nI{value}\n").as_bytes());
                b.push(0x86);
            }
            b.push(b'l');
        }
        b.push(b'l');
        b.push(b'.');
        b
    }

    fn push_packet(out: &mut Vec<u8>, kind: u32, payload: &[u8]) {
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&kind.to_le_bytes());
        out.extend_from_slice(&0.0f32.to_le_bytes());
        out.extend_from_slice(payload);
    }

    fn push_blob(out: &mut Vec<u8>, data: &[u8]) {
        if data.len() < 0xff {
            out.push(data.len() as u8);
        } else {
            out.push(0xff);
            let n = data.len();
            out.extend_from_slice(&[n as u8, (n >> 8) as u8, (n >> 16) as u8]);
        }
        out.extend_from_slice(data);
    }

    fn wg_roster_stream(players: &[(i64, &str, i64)], observers: &[(i64, &str, i64)]) -> Vec<u8> {
        let mut out = Vec::new();
        push_packet(&mut out, 0, &[1, 0, 0, 0, 1, 0, 0, 0, 0, 0]);
        let mut create = Vec::new();
        create.extend_from_slice(&1i32.to_le_bytes());
        create.extend_from_slice(&1i16.to_le_bytes());
        create.extend_from_slice(&[0u8; 32]);
        create.extend_from_slice(&1u32.to_le_bytes());
        create.push(0u8);
        push_packet(&mut out, 0x5, &create);

        let mut args = Vec::new();
        push_blob(&mut args, &roster_pickle(players));
        push_blob(&mut args, &roster_pickle(&[]));
        push_blob(&mut args, &roster_pickle(observers));

        let mut call = Vec::new();
        call.extend_from_slice(&1u32.to_le_bytes());
        call.extend_from_slice(&0u32.to_le_bytes());
        call.extend_from_slice(&(args.len() as u32).to_le_bytes());
        call.extend_from_slice(&args);
        push_packet(&mut out, 0x8, &call);
        out
    }

    fn lesta_roster_stream(players: &[(i64, &str, i64)], observers: &[(i64, &str, i64)]) -> Vec<u8> {
        let p_blob = roster_pickle(players);
        let b_blob = roster_pickle(&[]);
        let o_blob = roster_pickle(observers);
        let mut payload = vec![0u8; 9];
        payload.extend_from_slice(&0u32.to_le_bytes());
        for blk in [&p_blob, &b_blob, &o_blob] {
            payload.extend_from_slice(&(blk.len() as u32).to_le_bytes());
            payload.extend_from_slice(blk);
        }
        let mut out = Vec::new();
        push_packet(&mut out, 29, &payload);
        out
    }

    #[test]
    #[ignore = "release gate p20-12"]
    fn audit_p20_wg_clan_votes_before_realm_filtering() {
        use game::Region::{Asia, Cn, Ru};
        let mut arena = arena_of(&[vehicle("me", 0), vehicle("ally", 1), vehicle("EU", 2)]);
        arena.match_group = Some("clan".into());
        let ids = ids([("me".into(), 2000000001), ("ally".into(), 2000000002), ("EU".into(), 500000002)]);
        for guess in [Ru, Cn] {
            assert!(needs_vote(RegionSource::Guessed, guess, &arena, &HashMap::new()), "late WG roster after {guess:?}");
            assert!(!needs_vote(RegionSource::Forced, guess, &arena, &HashMap::new()));
            let (region, kept, _) = resolve_battle_roster(guess, RegionSource::Guessed, &arena, ids.clone());
            assert_eq!(region, Asia);
            assert_eq!(kept["EU"].human, Some(500000002));
        }
        assert!(cw::is_wg_cw(&arena, Ru), "a leftover region cannot enable a name search");
    }

    #[test]
    #[ignore = "release gate p20-1"]
    fn audit_p20_cross_server_clan_plans_route_initial_retry_and_refresh() {
        use game::Region::{Asia, Eu, Na};
        let mut arena = arena_of(&[vehicle("me", 0), vehicle("EU", 2), vehicle("NA", 2)]);
        arena.match_group = Some("clan".into());
        let ids = ids([("me".into(), 2000000001), ("EU".into(), 500000002), ("NA".into(), 1000000003)]);
        let (region, ids, dropped) = resolve_battle_roster(Asia, RegionSource::Detected, &arena, ids);
        assert_eq!((region, dropped), (Asia, 0));
        let opts = fetch::Options { mode: plan_a::Mode::Full, ..Default::default() }.of(&arena);
        assert_eq!(opts.mode, plan_a::Mode::NoApi);
        let mut cache = cache::PlayerCache::load(None);
        let plan = cache.live_plan(region, &arena, opts, &ids);
        assert!(!cw::all_in_region(&arena, &plan.players, Asia));
        let check = |p: &fetch::Plan| {
            let (parts, unresolved) = cw::split_plan(p);
            assert!(unresolved.is_empty());
            assert_eq!(parts.len(), 3);
            for (i, realm) in [Asia, Eu, Na].into_iter().enumerate() {
                let part = &parts.iter().find(|(r, _)| *r == realm).unwrap().1;
                assert_eq!(part.need_stats, [i == 0, i == 1, i == 2]);
                assert_eq!(part.players[i].wg_region(), Some(realm));
            }
        };
        check(&plan);
        let mut rows = plan.players.clone();
        for row in &mut rows {
            row.pending.clear();
            row.transient = true;
        }
        let mut retry = fetch::Refetch::default();
        let now = Instant::now();
        assert!(retry.next(&rows, opts, false, now).is_none());
        check(&retry.next(&rows, opts, false, now + fetch::REFETCH_DELAY).unwrap());
        check(&retry.next(&rows, opts, true, now).unwrap());
        for row in &mut rows {
            row.status = fetch::Status::Ready;
        }
        cache.store_wg_clan(&plan, &rows, opts, true);
        assert!(cache.plan(Asia, &["EU".into()], opts, cache::KEEP_SECS).need_stats[0]);
        let warm = cache.live_plan(Asia, &arena, opts, &ids);
        assert_eq!(warm.need_stats, [false; 3]);
        check(&warm.refresh(opts).unwrap());
        let missing = cache.live_plan(Asia, &arena, opts, &HashMap::new());
        let (parts, unresolved) = cw::split_plan(&missing);
        assert!(parts.is_empty());
        assert_eq!(unresolved, [0, 1, 2]);
    }

    #[test]
    #[ignore = "release gate p20-8"]
    fn audit_p20_cn_cli_verified_roster_with_cold_cache() {
        let root = std::env::temp_dir().join(format!("cn-cli-{}", std::process::id()));
        let _clean = CleanDir(root.clone());
        for path in ["model/export/defs", "replays"] {
            std::fs::create_dir_all(root.join(path)).unwrap();
        }
        std::fs::write(root.join("model/export/defs/15_11_0.json"), minimal_roster_defs("15_11_0")).unwrap();
        let file = root.join("replays/tempArenaInfo.json");
        let json = br#"{"vehicles":[{"id":1,"name":"me","relation":0,"shipId":1},{"id":2,"name":"ally","relation":1,"shipId":2}],"clientVersionFromXml":"15,11,0,1"}"#;
        std::fs::write(&file, json).unwrap();
        let arena = arena::parse_arena_bytes(json).unwrap();
        let mut cache = cache::PlayerCache::load(None);
        let opts = fetch::Options::default();
        let old = cache.plan(game::Region::Cn, &["ally".into()], opts, 0);
        let mut wrong = fetch::RawPlayer::new("ally");
        wrong.account_id = Some("7000000003".into());
        wrong.status = fetch::Status::Ready;
        cache.store(game::Region::Cn, &old, &[wrong], opts, true);
        let plan = || crate::standalone_plan(&file, &arena, game::Region::Cn, &root, fetch::Options::default(), &cache, false);
        let temp = root.join("replays/temp.wowsreplay");
        assert!(plan().players[1].account_id.is_none());
        std::fs::write(&temp, wg_roster_stream(&[(1, "me", 7000000001), (3, "ally", 7000000003)], &[])).unwrap();
        assert!(plan().players[1].account_id.is_none());
        std::fs::write(&temp, wg_roster_stream(&[(1, "me", 7000000001), (2, "ally", 7000000002)], &[])).unwrap();
        assert_eq!(checked_cn_file(&arena, &root, &file).unwrap().ids["ally"].human, Some(7000000002));
        assert_eq!(plan().players[1].account_id.as_deref(), Some("7000000002"));
        assert!(plan().need_stats[1]);
        let cold = crate::standalone_plan(&file, &arena, game::Region::Cn, &root, opts, &cache::PlayerCache::load(None), false);
        assert_eq!(cold.players[1].account_id.as_deref(), Some("7000000002"));
        let mut rows = cold.players.clone();
        rows[1].status = fetch::Status::Ready;
        cache.store(game::Region::Cn, &cold, &rows, opts, true);
        for force in [false, true] {
            let plan = crate::standalone_plan(&file, &arena, game::Region::Cn, &root, opts, &cache, force);
            assert_eq!(plan.need_stats[1], force);
            assert_eq!(plan.players[1].account_id.as_deref(), Some("7000000002"));
        }
    }

    #[tokio::test]
    async fn cn_roster_rejects_fresh_wrong_ship_and_checks_older_versioned_file() {
        let root = std::env::temp_dir().join(format!("cn-roster-choice-{}", std::process::id()));
        let _clean = CleanDir(root.clone());
        for path in ["model/export/defs", "profile", "replays/15.10", "replays/15.11"] {
            std::fs::create_dir_all(root.join(path)).unwrap();
        }
        std::fs::write(root.join("model/export/defs/15_11_0.json"), minimal_roster_defs("15_11_0")).unwrap();
        let file = root.join("profile/tempArenaInfo.json");
        let json = br#"{"vehicles":[{"id":1,"name":"me","relation":0,"shipId":1},{"id":2,"name":"ally","relation":1,"shipId":2}],"clientVersionFromXml":"15,11,0,1"}"#;
        std::fs::write(&file, json).unwrap();
        let arena = arena::parse_arena_bytes(json).unwrap();
        let right = root.join("replays/15.11/temp.wowsreplay");
        let wrong = root.join("replays/15.10/temp.wowsreplay");
        std::fs::write(&right, wg_roster_stream(&[(1, "me", 7000000001), (2, "ally", 7000000002)], &[])).unwrap();
        std::fs::File::options().write(true).open(&right).unwrap().set_modified(SystemTime::now() - Duration::from_secs(1353)).unwrap();
        std::fs::write(&wrong, wg_roster_stream(&[(1, "me", 7000000001), (3, "ally", 7000000003)], &[])).unwrap();
        for wait in [RosterWait::Complete, RosterWait::Vote] {
            let ids = tokio::time::timeout(Duration::from_secs(2), roster_ids_wait(&arena, &root, &file, wait)).await.unwrap();
            assert_eq!(ids["ally"].human, Some(7000000002));
        }
    }

    #[tokio::test]
    async fn audit_u18_10_roster_path_re_resolved_each_poll() {
        let cn_fut = async {
            let root = std::env::temp_dir().join(format!("potato-radar-u18-10-cn-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            let _clean = CleanDir(root.clone());
            let (game, data) = (root.join("game"), root.join("data"));
            let profile = game.join("profile");
            let old_ver = game.join("replays").join("15.10.0.0");
            let cur_ver = game.join("replays").join("15.11.0.0");
            let defs_dir = data.join("model").join("export").join("defs");
            std::fs::create_dir_all(&profile).unwrap();
            std::fs::create_dir_all(&old_ver).unwrap();
            std::fs::create_dir_all(&defs_dir).unwrap();
            std::fs::write(defs_dir.join("15_11_0.json"), minimal_roster_defs("15_11_0")).unwrap();

            let arena_file = profile.join("tempArenaInfo.json");
            let arena_json = br#"{"vehicles":[{"id":1,"name":"me","relation":0,"shipId":1},{"id":2,"name":"ally1","relation":1,"shipId":2}],"matchGroup":"pvp","playersPerTeam":12,"clientVersionFromXml":"15,11,0,1"}"#;
            std::fs::write(&arena_file, arena_json).unwrap();
            let arena = arena::parse_arena_bytes(arena_json).unwrap();

            let stream = wg_roster_stream(&[(1, "me", 7_000_000_001), (2, "ally1", 7_000_000_002)], &[]);
            let defs = live::Defs::load(&defs_dir, "15,11,0,1").unwrap();
            assert_eq!(live::replay::accounts(defs, &stream).len(), 2);

            let cur_ver_spawn = cur_ver.clone();
            let stream_spawn = stream.clone();
            let writer = tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(150)).await;
                std::fs::create_dir_all(&cur_ver_spawn).unwrap();
                std::fs::write(cur_ver_spawn.join("temp.wowsreplay"), stream_spawn).unwrap();
            });

            let waited = tokio::time::timeout(Duration::from_secs(4), roster_ids(&arena, &data, &arena_file, game::Region::Cn)).await;
            let _ = writer.await;
            let ids = waited.expect("roster_ids timed out because replay_path stayed frozen at profile/temp.wowsreplay");
            assert_eq!(ids.len(), 2);
        };

        let lesta_fut = async {
            let root = std::env::temp_dir().join(format!("potato-radar-u18-10-lesta-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            let _clean = CleanDir(root.clone());
            let (replays, data) = (root.join("game").join("replays"), root.join("data"));
            let defs_dir = data.join("model").join("export").join("defs");
            std::fs::create_dir_all(&replays).unwrap();
            std::fs::create_dir_all(&defs_dir).unwrap();
            std::fs::write(defs_dir.join("26_12_0.json"), minimal_roster_defs("26_12_0")).unwrap();

            let arena_file = replays.join("tempArenaInfo.json");
            let arena_json = br#"{"vehicles":[{"id":1,"name":"me","relation":0,"shipId":1},{"id":2,"name":"ally1","relation":1,"shipId":2}],"matchGroup":"pvp","playersPerTeam":12,"clientVersionFromXml":"26,12,0,1"}"#;
            std::fs::write(&arena_file, arena_json).unwrap();
            let arena = arena::parse_arena_bytes(arena_json).unwrap();

            let stream = lesta_roster_stream(&[(1, "me", 100_000_001), (2, "ally1", 100_000_002)], &[]);
            let mut check = stream.clone();
            live::lesta::renumber_all(&mut check);
            let defs = live::Defs::load(&defs_dir, "26,12,0,1").unwrap();
            assert_eq!(live::replay::accounts(defs, &check).len(), 2);

            let replay_spawn = replays.join("temp.korablireplay");
            let writer = tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(150)).await;
                std::fs::write(replay_spawn, stream).unwrap();
            });

            let waited = tokio::time::timeout(Duration::from_secs(4), roster_ids_wait(&arena, &data, &arena_file, RosterWait::Vote)).await;
            let _ = writer.await;
            let ids = waited.expect("roster_ids_wait timed out because replay_path stayed frozen at temp.wowsreplay");
            let (region, kept, _) = resolve_roster(game::Region::Asia, RegionSource::Guessed, &arena.vehicles, ids);
            assert_eq!(region, game::Region::Ru);
            assert_eq!(kept.len(), 2);
        };

        tokio::join!(cn_fut, lesta_fut);
    }

    #[test]
    fn audit_u18_11_observers_do_not_wipe_battle_roster() {
        let defs: live::Defs = serde_json::from_str(&minimal_roster_defs("15_11_0")).unwrap();
        let stream = wg_roster_stream(
            &[(1, "me", 7_000_000_001), (2, "ally1", 7_000_000_002)],
            &[(3, "obs1", 7_000_000_003), (4, "obs2", 7_000_000_004), (5, "obs3", 7_000_000_005)],
        );
        let decoded = live::replay::accounts(defs, &stream);
        assert_eq!(decoded.len(), 2, "live::replay::accounts must exclude observers: {decoded:?}");
        assert!(!decoded.contains_key("obs1"));

        let vehicles = vec![vehicle("me", 0), vehicle("ally1", 1)];
        let (region_g, kept_g, _) = resolve_roster(game::Region::Asia, RegionSource::Guessed, &vehicles, decoded.clone());
        let (region_cn, kept_cn, _) = resolve_roster(game::Region::Cn, RegionSource::Detected, &vehicles, decoded);

        assert_eq!(region_g, game::Region::Cn);
        assert_eq!(kept_g.len(), 2);
        assert_eq!(region_cn, game::Region::Cn);
        assert_eq!(kept_cn.len(), 2);
    }

    #[tokio::test]
    async fn audit_u18_12_no_vote_wait_without_two_own_side_humans() {
        let vehicles = vec![vehicle("me", 0), vehicle("enemy1", 2)];
        let me_only = ids([("me".into(), 676_290_577)]);
        assert!(
            roster_wait_done(RosterWait::Vote, &arena_of(&vehicles), &me_only),
            "1v1 with 1 own-side human can never reach 2 own-side voters"
        );
        assert!(roster_wait_done(RosterWait::Vote, &arena_of(&[vehicle("me", 0), vehicle(":Bot", 1)]), &HashMap::new()));
        assert!(!roster_wait_done(RosterWait::Complete, &arena_of(&[vehicle("me", 0), vehicle(":Bot", 2)]), &HashMap::new()));

        let root = std::env::temp_dir().join(format!("potato-radar-u18-12-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let _clean = CleanDir(root.clone());
        let (replays, data) = (root.join("game").join("replays"), root.join("data"));
        let defs_dir = data.join("model").join("export").join("defs");
        std::fs::create_dir_all(&replays).unwrap();
        std::fs::create_dir_all(&defs_dir).unwrap();
        std::fs::write(defs_dir.join("15_11_0.json"), minimal_roster_defs("15_11_0")).unwrap();

        let arena_file = replays.join("tempArenaInfo.json");
        let arena_json = br#"{"vehicles":[{"id":1,"name":"me","relation":0,"shipId":1},{"id":2,"name":":Bot","relation":2,"shipId":2}],"matchGroup":"pvp","playersPerTeam":1,"clientVersionFromXml":"15,11,0,1"}"#;
        std::fs::write(&arena_file, arena_json).unwrap();
        let arena = arena::parse_arena_bytes(arena_json).unwrap();

        let waited = tokio::time::timeout(
            Duration::from_secs(3),
            roster_ids_wait(&arena, &data, &arena_file, initial_roster_wait(game::Region::Asia, RegionSource::Guessed)),
        )
        .await;
        assert!(waited.is_ok(), "solo training room stalled waiting for 2 own-side voters");

        // pve_tutorial / event with allied localisation-key bot has only 1 own-side human -> must not wait for Vote.
        for group in ["pve_tutorial", "event"] {
            let key_bot_json = serde_json::json!({
                "vehicles": [
                    {"id": 1, "name": "me", "relation": 0, "shipId": 1},
                    {"id": 2, "name": "IDS_OP_CONVOY_FLAGSHIP", "relation": 1, "shipId": 2}
                ],
                "matchGroup": group,
                "playersPerTeam": 12,
                "clientVersionFromXml": "15,11,0,1"
            })
            .to_string();
            let key_arena = arena::parse_arena_bytes(key_bot_json.as_bytes()).unwrap();
            assert_eq!(own_side_humans(&key_arena), 1, "{group}: allied key bot must not count as human");
            assert!(roster_wait_done(RosterWait::Vote, &key_arena, &HashMap::new()));
            std::fs::write(&arena_file, key_bot_json).unwrap();
            let waited = tokio::time::timeout(
                Duration::from_secs(2),
                roster_ids_wait(&key_arena, &data, &arena_file, initial_roster_wait(game::Region::Asia, RegionSource::Guessed)),
            )
            .await;
            assert!(waited.is_ok(), "{group} with solo human + allied IDS_OP_* bot must not stall");
        }

        // pvp with allied IDS_SNIPER still counts 2 own-side humans.
        let pvp_key_arena = arena::parse_arena_bytes(
            br#"{"vehicles":[{"id":1,"name":"me","relation":0,"shipId":1},{"id":2,"name":"IDS_SNIPER","relation":1,"shipId":2}],"matchGroup":"pvp","playersPerTeam":12}"#,
        )
        .unwrap();
        assert_eq!(own_side_humans(&pvp_key_arena), 2);
        assert!(!roster_wait_done(RosterWait::Vote, &pvp_key_arena, &HashMap::new()));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn full_inputs_filters_unsound_and_mismatched_ladders() {
        let dir = std::env::temp_dir().join(format!("potato-radar-full-ladders-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let _clean = CleanDir(dir.clone());
        std::fs::create_dir_all(&dir).unwrap();

        let ladders_ans = serde_json::json!({
            "accounts": [],
            "clans_of": [],
            "ladders": [
                {"id": 0, "age": 0, "trusted": true, "data": {"clan_id": 0, "tag": "ZERO"}},
                {"id": 1001, "age": 0, "trusted": true, "data": {"clan_id": -5, "tag": "NEG"}},
                {"id": 1001, "age": 0, "trusted": true, "data": {"clan_id": 1002, "tag": "MISMATCH"}},
                {"id": 1001, "age": 0, "trusted": true, "data": {"clan_id": 1001, "tag": "A".repeat(33)}},
                {"id": 1001, "age": 0, "trusted": true, "data": {"clan_id": 1001, "tag": "BAD\x1b"}},
                {"id": 1001, "age": 0, "trusted": true, "data": {"clan_id": 1001, "tag": "GOOD", "league": 1, "division": 1}}
            ],
            "ticket": null,
            "task": null
        })
        .to_string();
        let (addr, srv) = stand_in_relay(vec![("/v1/lookup", "200 OK", ladders_ans)]).await;
        std::fs::write(dir.join(relay::PLACE_FILE), serde_json::json!({"urls": [format!("http://{addr}")], "ca": "", "issued": 1, "public": false}).to_string()).unwrap();
        std::fs::write(dir.join("relay-key.txt"), "1.secret\n").unwrap();
        let relay = Arc::new(Relay::new_plain_for_test(&dir).unwrap());

        let mut clients = fetch::Clients::new().unwrap();
        clients.vortex.answer = Some(Arc::new(|_| (Duration::ZERO, None)));
        clients.wg.answer = Some(Arc::new(|_| (Duration::ZERO, None)));

        let mut p = fetch::RawPlayer::new("C1");
        p.clan = Some(fetch::PlayerClan { clan_id: Some(1001), tag: Some("GOOD".into()), role: None, joined_at: None });
        let clans_file = dir.join("clans.json");
        let _ = full_inputs(
            &clients,
            game::Region::Asia,
            &[p],
            fetch::Options { mode: plan_a::Mode::Full, ..Default::default() },
            clans_file.clone(),
            &[],
            Some(relay),
        )
        .await;
        let _ = srv.await.unwrap();

        let saved = cache::ClanCache::load(Some(clans_file));
        assert!(saved.get(game::Region::Asia, 0).is_none());
        assert!(saved.get(game::Region::Asia, -5).is_none());
        assert!(saved.get(game::Region::Asia, 1002).is_none());
        let ok = saved.get(game::Region::Asia, 1001).expect("valid ladder must be cached");
        assert_eq!(ok.tag.as_deref(), Some("GOOD"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn lineup_publishes_before_hedge_elapses_and_fetches_start_after_deadline() {
        use tokio::io::AsyncReadExt;

        let data = std::env::temp_dir().join(format!("potato-radar-hedge-silent-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        let _clean = CleanDir(data.clone());
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("expected.json"), r#"{"data":{"3248404240":{"average_damage_dealt":50000.0,"average_frags":0.8,"win_rate":50.0}}}"#).unwrap();
        let file = data.join("tempArenaInfo.json");
        std::fs::write(
            &file,
            r#"{"clientVersionFromXml":"15,11,0,1","vehicles":[{"id":1,"name":"Ally1","relation":0,"shipId":3248404240},{"id":2,"name":"Enemy1","relation":2,"shipId":3248404240}],"matchGroup":"pvp","dateTime":"18.12.2026 06:00:00"}"#,
        )
        .unwrap();
        write_test_roster_files(&data, &[(1, 2_000_001_001, "Ally1"), (2, 2_000_002_001, "Enemy1")]);
        let fought = fetch::Combat { battles: 500, wins: 250, damage: 25_000_000, frags: 400, survived: 180 };
        let ally = fetch::RawPlayer { account_id: Some("2000001001".into()), status: fetch::Status::Ready, overall: fought, solo: fought, ..fetch::RawPlayer::new("Ally1") };
        let mut cache = cache::PlayerCache::load(Some(data.join("players.json")));
        let plan = cache.plan(game::Region::Asia, &["Ally1".into()], fetch::Options::default(), cache::KEEP_SECS);
        cache.store(game::Region::Asia, &plan, &[ally], fetch::Options::default(), true);
        cache.save().unwrap();

        let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = silent.local_addr().unwrap();
        let lookup_accepted = Arc::new(Mutex::new(None::<Instant>));
        let lookup_accepted_s = lookup_accepted.clone();
        let srv = tokio::spawn(async move {
            let mut open = Vec::new();
            while let Ok((mut s, _)) = silent.accept().await {
                lookup_accepted_s.lock().unwrap().get_or_insert_with(Instant::now);
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf).await;
                open.push(s);
            }
        });
        std::fs::write(data.join(relay::PLACE_FILE), serde_json::json!({"urls": [format!("http://{addr}")], "ca": "", "issued": 1, "public": false}).to_string()).unwrap();
        std::fs::write(data.join("relay-key.txt"), "1.secret\n").unwrap();
        let relay = Arc::new(Relay::new_plain_for_test(&data).unwrap());
        relay.warm().await;

        let state = Arc::new(Mutex::new(Served::default()));
        let mut settle = Settle { settler: Settler::new(data.clone(), data.join("no-replays"), None), current: String::new(), state: state.clone(), learner: None };
        let started = Instant::now();
        let fetch_snap = Arc::new(Mutex::new(None::<(Instant, Option<String>, bool, Option<game::Region>)>));
        let fetch_snap_f = fetch_snap.clone();
        let state_f = state.clone();

        let state_chk = state.clone();
        let mut ticks = 0usize;
        one_battle_with(
            &file,
            arena::read_arena(&file).unwrap(),
            game::Region::Asia,
            RegionSource::Detected,
            &data,
            fetch::Options::default(),
            false,
            None,
            Some(&relay),
            None,
            &[],
            &state,
            &data,
            &mut settle,
            move || {
                ticks += 1;
                let ready = state_chk.lock().unwrap().battle.as_ref().and_then(|b| serde_json::from_str::<serde_json::Value>(b).ok()).is_some_and(|v| enemy(&v, "Enemy1")["status"] == "ready");
                ready || ticks > 20
            },
            fetch::Clients::new().unwrap(),
            move |_clients, _region, plan, _opts, tx, refresh| {
                let fetch_snap_f = fetch_snap_f.clone();
                let state_f = state_f.clone();
                async move {
                    if !refresh {
                        let mut slot = fetch_snap_f.lock().unwrap();
                        if slot.is_none() {
                            let st = state_f.lock().unwrap();
                            *slot = Some((Instant::now(), st.battle.clone(), st.fetching, st.region));
                        }
                    }
                    for (i, p) in plan.players.iter().enumerate().filter(|(i, _)| plan.need_stats[*i]) {
                        let mut p = p.clone();
                        p.status = fetch::Status::Ready;
                        drop(tx.send((i, fetch::Update::Stats(p), refresh)));
                    }
                }
            },
        )
        .await
        .unwrap();

        assert!(lookup_accepted.lock().unwrap().is_some(), "lookup reached server");
        let (fetch_at, battle_at_fetch, fetching, region) = fetch_snap.lock().unwrap().clone().expect("own fetch started");
        let lineup: serde_json::Value = serde_json::from_str(&battle_at_fetch.expect("lineup published before own fetch started")).unwrap();
        assert!(fetching);
        assert_eq!(region, Some(game::Region::Asia));
        assert_eq!(lineup["allies"]["players"][0]["status"], "ready");
        assert_eq!(enemy(&lineup, "Enemy1")["pending"], serde_json::json!(["stats"]));
        let since_spawn = fetch_at.saturating_duration_since(started);
        assert!(since_spawn >= Duration::from_millis(relay::HEDGE_MS - 100), "own fetch started too early: {since_spawn:?}");

        // One hedge timeout already counted by one_battle_with; two more trip only the hedge breaker.
        assert!(!relay.hedge_resting());
        assert!(!relay.resting());
        relay.hedged(false);
        assert!(!relay.hedge_resting());
        relay.hedged(false);
        assert!(relay.hedge_resting());
        assert!(!relay.resting());

        srv.abort();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn shared_cache_answer_inside_hedge_republishes_lineup_before_fetch() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let data = std::env::temp_dir().join(format!("potato-radar-hedge-hit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        let _clean = CleanDir(data.clone());
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("expected.json"), r#"{"data":{"3248404240":{"average_damage_dealt":50000.0,"average_frags":0.8,"win_rate":50.0}}}"#).unwrap();
        let file = data.join("tempArenaInfo.json");
        std::fs::write(
            &file,
            r#"{"clientVersionFromXml":"15,11,0,1","vehicles":[{"id":1,"name":"Ally1","relation":0,"shipId":3248404240},{"id":2,"name":"Enemy1","relation":2,"shipId":3248404240},{"id":3,"name":"Enemy2","relation":2,"shipId":3248404240},{"id":4,"name":"Enemy3","relation":2,"shipId":3248404240}],"matchGroup":"pvp","dateTime":"18.12.2026 06:00:00"}"#,
        )
        .unwrap();
        write_test_roster_files(&data, &[(1, 2_000_001_001, "Ally1"), (2, 2_000_002_001, "Enemy1"), (3, 2_000_002_002, "Enemy2"), (4, 2_000_002_003, "Enemy3")]);
        let fought = fetch::Combat { battles: 500, wins: 250, damage: 25_000_000, frags: 400, survived: 180 };
        let ally = fetch::RawPlayer { account_id: Some("2000001001".into()), status: fetch::Status::Ready, overall: fought, solo: fought, ..fetch::RawPlayer::new("Ally1") };
        let mut cache = cache::PlayerCache::load(Some(data.join("players.json")));
        let plan = cache.plan(game::Region::Asia, &["Ally1".into()], fetch::Options::default(), cache::KEEP_SECS);
        cache.store(game::Region::Asia, &plan, &[ally], fetch::Options::default(), true);
        cache.save().unwrap();

        let stats = serde_json::json!({
            "account": {"hidden": false, "pvp": {"battles": 500, "wins": 300, "damage": 30_000_000, "frags": 500, "survived": 200}, "solo": {"battles": 400, "wins": 240, "damage": 24_000_000, "frags": 400, "survived": 160}, "karma": null, "base_xp": null, "deep": null},
            "ships": {"3248404240": {"battles": 500, "wins": 300, "damage": 30_000_000, "frags": 500, "survived": 200}}
        });
        let lookup_ans = serde_json::json!({
            "accounts": [
                {"id": 2_000_002_001_u64, "age": 30, "trusted": true, "data": stats},
                {"id": 2_000_002_002_u64, "age": 3660, "trusted": false, "data": stats}
            ],
            "clans_of": [],
            "ladders": [],
            "ticket": null,
            "tasks": []
        })
        .to_string();

        let lineup_observed = Arc::new(tokio::sync::Notify::new());
        let release_answer = lineup_observed.clone();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut req = Vec::new();
            let mut buf = [0u8; 4096];
            let head_end = loop {
                let n = s.read(&mut buf).await.unwrap();
                req.extend_from_slice(&buf[..n]);
                if let Some(at) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                    break at + 4;
                }
            };
            let head = String::from_utf8_lossy(&req[..head_end]).to_ascii_lowercase();
            let len: usize = head.lines().find_map(|l| l.strip_prefix("content-length:")).map_or(0, |v| v.trim().parse().unwrap());
            while req.len() < head_end + len {
                let n = s.read(&mut buf).await.unwrap();
                req.extend_from_slice(&buf[..n]);
            }
            tokio::time::timeout(Duration::from_secs(5), release_answer.notified()).await.expect("lineup was published before cache answered");
            let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{lookup_ans}", lookup_ans.len());
            let _ = s.write_all(resp.as_bytes()).await;
        });

        std::fs::write(data.join(relay::PLACE_FILE), serde_json::json!({"urls": [format!("http://{addr}")], "ca": "", "issued": 1, "public": false}).to_string()).unwrap();
        std::fs::write(data.join("relay-key.txt"), "1.secret\n").unwrap();
        let relay = Arc::new(Relay::new_plain_for_test(&data).unwrap());
        // Pre-seed 2 timeouts so the in-time answer inside one_battle_with must reset the slow counter.
        relay.hedged(false);
        relay.hedged(false);

        let state = Arc::new(Mutex::new(Served::default()));
        let mut settle = Settle { settler: Settler::new(data.clone(), data.join("no-replays"), None), current: String::new(), state: state.clone(), learner: None };
        let watcher = tokio::spawn({
            let state = state.clone();
            async move {
                loop {
                    let snap = state.lock().unwrap().battle.clone();
                    if let Some(b) = snap {
                        let view = serde_json::from_str::<serde_json::Value>(&b).unwrap();
                        lineup_observed.notify_one();
                        return view;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            }
        });

        let view_at_fetch = Arc::new(Mutex::new(None::<serde_json::Value>));
        let view_at_fetch_f = view_at_fetch.clone();
        let state_f = state.clone();
        let state_chk = state.clone();
        let mut ticks = 0usize;
        one_battle_with(
            &file,
            arena::read_arena(&file).unwrap(),
            game::Region::Asia,
            RegionSource::Detected,
            &data,
            fetch::Options::default(),
            false,
            None,
            Some(&relay),
            None,
            &[],
            &state,
            &data,
            &mut settle,
            move || {
                ticks += 1;
                let ready = state_chk.lock().unwrap().battle.as_ref().and_then(|b| serde_json::from_str::<serde_json::Value>(b).ok()).is_some_and(|v| enemy(&v, "Enemy3")["status"] == "ready");
                ready || ticks > 20
            },
            fetch::Clients::new().unwrap(),
            move |_clients, _region, plan, _opts, tx, refresh| {
                let view_at_fetch_f = view_at_fetch_f.clone();
                let state_f = state_f.clone();
                async move {
                    if !refresh {
                        let b = state_f.lock().unwrap().battle.clone().unwrap();
                        *view_at_fetch_f.lock().unwrap() = Some(serde_json::from_str(&b).unwrap());
                    }
                    for (i, p) in plan.players.iter().enumerate().filter(|(i, _)| plan.need_stats[*i]) {
                        let mut p = p.clone();
                        p.status = fetch::Status::Ready;
                        drop(tx.send((i, fetch::Update::Stats(p), refresh)));
                    }
                }
            },
        )
        .await
        .unwrap();

        srv.await.unwrap();
        let first_view = watcher.await.unwrap();
        assert_eq!(first_view["allies"]["players"][0]["status"], "ready");
        assert_eq!(enemy(&first_view, "Enemy1")["status"], "unavailable");
        assert_eq!(enemy(&first_view, "Enemy2")["status"], "unavailable");

        let republished = view_at_fetch.lock().unwrap().clone().expect("fetch ran for Enemy3");
        assert_eq!(enemy(&republished, "Enemy1")["status"], "ready");
        assert_eq!(enemy(&republished, "Enemy2")["status"], "ready");
        assert_eq!(enemy(&republished, "Enemy3")["status"], "unavailable");

        // The in-time answer reset `slow`, so two more hedge timeouts do not trip the hedge breaker.
        relay.hedged(false);
        relay.hedged(false);
        assert!(!relay.hedge_resting());
        assert!(!relay.resting());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn hedge_rest_skips_wait_and_still_uses_late_ticket() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let data = std::env::temp_dir().join(format!("potato-radar-hedge-rest-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        let _clean = CleanDir(data.clone());
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("expected.json"), r#"{"data":{"3248404240":{"average_damage_dealt":50000.0,"average_frags":0.8,"win_rate":50.0}}}"#).unwrap();
        let file = data.join("tempArenaInfo.json");
        std::fs::write(
            &file,
            r#"{"clientVersionFromXml":"15,11,0,1","vehicles":[{"id":1,"name":"Ally1","relation":0,"shipId":3248404240},{"id":2,"name":"Enemy1","relation":2,"shipId":3248404240},{"id":3,"name":"Enemy2","relation":2,"shipId":3248404240}],"matchGroup":"pvp","dateTime":"18.12.2026 06:00:00"}"#,
        )
        .unwrap();
        write_test_roster_files(&data, &[(1, 2_000_001_001, "Ally1"), (2, 2_000_002_001, "Enemy1"), (3, 2_000_002_002, "Enemy2")]);
        let fought = fetch::Combat { battles: 500, wins: 250, damage: 25_000_000, frags: 400, survived: 180 };
        let ally = fetch::RawPlayer { account_id: Some("2000001001".into()), status: fetch::Status::Ready, overall: fought, solo: fought, ..fetch::RawPlayer::new("Ally1") };
        let mut cache = cache::PlayerCache::load(Some(data.join("players.json")));
        let plan = cache.plan(game::Region::Asia, &["Ally1".into()], fetch::Options::default(), cache::KEEP_SECS);
        cache.store(game::Region::Asia, &plan, &[ally], fetch::Options::default(), true);
        cache.save().unwrap();

        let lookup_ans = serde_json::json!({
            "accounts": [],
            "clans_of": [],
            "ladders": [],
            "ticket": "late-ticket-1",
            "tasks": []
        })
        .to_string();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let release_lookup = Arc::new(tokio::sync::Notify::new());
        let release_lookup_s = release_lookup.clone();
        let lookup_released = Arc::new(AtomicBool::new(false));
        let lookup_released_s = lookup_released.clone();
        let lookup_replied = Arc::new(AtomicBool::new(false));
        let lookup_replied_s = lookup_replied.clone();
        let upload_done = Arc::new(AtomicBool::new(false));
        let upload_done_s = upload_done.clone();
        let srv = tokio::spawn(async move {
            async fn read_http(s: &mut tokio::net::TcpStream) -> (String, Vec<u8>) {
                let mut req = Vec::new();
                let mut buf = [0u8; 4096];
                let head_end = loop {
                    let n = s.read(&mut buf).await.unwrap();
                    assert!(n > 0, "unexpected EOF reading HTTP headers");
                    req.extend_from_slice(&buf[..n]);
                    if let Some(at) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                        break at + 4;
                    }
                };
                let head = String::from_utf8_lossy(&req[..head_end]).to_ascii_lowercase();
                let len: usize = head.lines().find_map(|l| l.strip_prefix("content-length:")).map_or(0, |v| v.trim().parse().unwrap());
                while req.len() < head_end + len {
                    let n = s.read(&mut buf).await.unwrap();
                    assert!(n > 0, "unexpected EOF reading HTTP body");
                    req.extend_from_slice(&buf[..n]);
                }
                let path = head.split_whitespace().nth(1).unwrap_or_default().to_string();
                (path, req[head_end..head_end + len].to_vec())
            }

            // 1. Hold /v1/lookup's answer until the test sees own fetches start without waiting HEDGE_MS.
            let (mut s1, _) = listener.accept().await.unwrap();
            let (lookup_path, _) = read_http(&mut s1).await;
            tokio::time::timeout(Duration::from_secs(10), release_lookup_s.notified())
                .await
                .expect("own fetch started before lookup answer was released");
            lookup_released_s.store(true, Ordering::Release);
            let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{lookup_ans}", lookup_ans.len());
            let _ = s1.write_all(resp.as_bytes()).await;
            let _ = s1.shutdown().await;
            lookup_replied_s.store(true, Ordering::Release);

            // 2. /v1/upload arrives using the late answer's ticket.
            let (mut s2, _) = listener.accept().await.unwrap();
            let (upload_path, raw_body) = read_http(&mut s2).await;
            let plain = relay::gunzip_for_test(&raw_body).unwrap();
            let upload_json: serde_json::Value = serde_json::from_slice(&plain).unwrap();
            let _ = s2.write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
            upload_done_s.store(true, Ordering::Release);
            (lookup_path, upload_path, upload_json)
        });

        std::fs::write(data.join(relay::PLACE_FILE), serde_json::json!({"urls": [format!("http://{addr}")], "ca": "", "issued": 1, "public": false}).to_string()).unwrap();
        std::fs::write(data.join("relay-key.txt"), "1.secret\n").unwrap();
        let relay = Arc::new(Relay::new_plain_for_test(&data).unwrap());
        relay.warm().await;
        relay.hedged(false);
        relay.hedged(false);
        relay.hedged(false);
        assert!(relay.hedge_resting());
        assert!(!relay.resting());

        let state = Arc::new(Mutex::new(Served::default()));
        let mut settle = Settle { settler: Settler::new(data.clone(), data.join("no-replays"), None), current: String::new(), state: state.clone(), learner: None };
        let started_before_lookup_release = Arc::new(Mutex::new(None::<bool>));
        let started_before_lookup_release_f = started_before_lookup_release.clone();
        let lineup_ready_at_fetch = Arc::new(Mutex::new(false));
        let lineup_ready_f = lineup_ready_at_fetch.clone();
        let state_f = state.clone();
        let state_n = state.clone();
        let lookup_replied_n = lookup_replied.clone();
        let release_lookup_f = release_lookup.clone();
        let lookup_released_f = lookup_released.clone();
        let mut ticks = 0usize;

        one_battle_with(
            &file,
            arena::read_arena(&file).unwrap(),
            game::Region::Asia,
            RegionSource::Detected,
            &data,
            fetch::Options::default(),
            false,
            None,
            Some(&relay),
            None,
            &[],
            &state,
            &data,
            &mut settle,
            move || {
                ticks += 1;
                if upload_done.load(Ordering::Acquire) {
                    return true;
                }
                if lookup_replied_n.load(Ordering::Acquire) {
                    state_n.lock().unwrap().refresh = true;
                }
                ticks > 40
            },
            fetch::Clients::new().unwrap(),
            move |clients, _region, plan, _opts, tx, refresh| {
                let started_before_lookup_release_f = started_before_lookup_release_f.clone();
                let lineup_ready_f = lineup_ready_f.clone();
                let state_f = state_f.clone();
                let release_lookup_f = release_lookup_f.clone();
                let lookup_released_f = lookup_released_f.clone();
                async move {
                    if !refresh {
                        let mut slot = started_before_lookup_release_f.lock().unwrap();
                        if slot.is_none() {
                            *slot = Some(!lookup_released_f.load(Ordering::Acquire));
                            *lineup_ready_f.lock().unwrap() = state_f.lock().unwrap().battle.is_some();
                            release_lookup_f.notify_one();
                        }
                    }
                    for (i, p) in plan.players.iter().enumerate().filter(|(i, _)| plan.need_stats[*i]) {
                        let mut p = p.clone();
                        if !refresh && p.name != "Enemy1" {
                            p.status = fetch::Status::Unavailable;
                        } else {
                            if !refresh && p.name == "Enemy1" {
                                if let Some(sink) = &clients.sink {
                                    let sample = serde_json::json!({
                                        "account": {"hidden": false, "pvp": {"battles": 500, "wins": 300, "damage": 30_000_000, "frags": 500, "survived": 200}, "solo": {"battles": 400, "wins": 240, "damage": 24_000_000, "frags": 400, "survived": 160}, "karma": null, "base_xp": null, "deep": null},
                                        "ships": {"3248404240": {"battles": 500, "wins": 300, "damage": 30_000_000, "frags": 500, "survived": 200}}
                                    });
                                    sink.lock().unwrap().stats.push((2_000_002_001, serde_json::from_value(sample).unwrap()));
                                }
                            }
                            p.status = fetch::Status::Ready;
                        }
                        drop(tx.send((i, fetch::Update::Stats(p), refresh)));
                    }
                }
            },
        )
        .await
        .unwrap();

        let (lookup_path, upload_path, upload_json) = tokio::time::timeout(Duration::from_secs(10), srv).await.expect("upload arrived").unwrap();
        assert!(*lineup_ready_at_fetch.lock().unwrap(), "lineup was not published before own fetches");
        assert_eq!(
            *started_before_lookup_release.lock().unwrap(),
            Some(true),
            "own fetch did not start before mock released lookup answer"
        );
        assert_eq!(lookup_path, "/v1/lookup");
        assert_eq!(upload_path, "/v1/upload");
        assert_eq!(upload_json["ticket"], "late-ticket-1");
        assert_eq!(upload_json["stats"][0][0], 2_000_002_001_u64);
        assert!(relay.hedge_resting());
        assert!(!relay.resting());
    }

    /// The server's 收到 within HEDGE_MS stretches the wait to HEARD_MS; without it, or heard too late, HEDGE_MS stands.
    #[tokio::test(start_paused = true)]
    async fn heard_stretches_the_wait_for_the_cache() {
        let wait = |heard_at: Option<u64>, answer_at: u64| async move {
            let asked_at = tokio::time::Instant::now();
            let (tx, mut rx) = tokio::sync::oneshot::channel();
            let mut job = tokio::spawn(async move {
                if let Some(at) = heard_at {
                    tokio::time::sleep(Duration::from_millis(at)).await;
                    let _ = tx.send(());
                } else {
                    drop(tx);
                }
                tokio::time::sleep_until(asked_at + Duration::from_millis(answer_at)).await;
                7
            });
            let got = wait_for_cache(&mut job, &mut rx, asked_at, asked_at + Duration::from_millis(relay::HEDGE_MS)).await;
            got.map(|g| g.unwrap())
        };
        assert_eq!(wait(Some(100), 2_000).await, Some(7));
        assert_eq!(wait(Some(100), relay::HEARD_MS + 100).await, None);
        assert_eq!(wait(None, 2_000).await, None);
        assert_eq!(wait(Some(relay::HEDGE_MS + 100), 2_000).await, None);
        assert_eq!(wait(None, 300).await, Some(7));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_eu_battle_asks_the_cache() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        let data = std::env::temp_dir().join(format!("potato-radar-non-asia-hedge-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        let _clean = CleanDir(data.clone());
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("expected.json"), r#"{"data":{"3248404240":{"average_damage_dealt":50000.0,"average_frags":0.8,"win_rate":50.0}}}"#).unwrap();
        let file = data.join("tempArenaInfo.json");
        std::fs::write(
            &file,
            r#"{"clientVersionFromXml":"15,11,0,1","vehicles":[{"id":1,"name":"Ally1","relation":0,"shipId":3248404240},{"id":2,"name":"Enemy1","relation":2,"shipId":3248404240}],"matchGroup":"pvp","dateTime":"18.12.2026 06:00:00"}"#,
        )
        .unwrap();
        write_test_roster_files(&data, &[(1, 500_001_001, "Ally1"), (2, 500_002_001, "Enemy1")]);

        let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = silent.local_addr().unwrap();
        let accepted = Arc::new(AtomicUsize::new(0));
        let accepted_s = accepted.clone();
        let srv = tokio::spawn(async move {
            while let Ok((_s, _)) = silent.accept().await {
                accepted_s.fetch_add(1, Ordering::Release);
            }
        });
        std::fs::write(data.join(relay::PLACE_FILE), serde_json::json!({"urls": [format!("http://{addr}")], "ca": "", "issued": 1, "public": false}).to_string()).unwrap();
        std::fs::write(data.join("relay-key.txt"), "1.secret\n").unwrap();
        let relay = Arc::new(Relay::new_plain_for_test(&data).unwrap());
        relay.warm().await;
        // Pre-seed 2 slow timeouts: a cache hanging up is not a 3rd (all five regions ask it since 2026-12-19).
        relay.hedged(false);
        relay.hedged(false);
        assert!(!relay.hedge_resting());

        let state = Arc::new(Mutex::new(Served::default()));
        let mut settle = Settle { settler: Settler::new(data.clone(), data.join("no-replays"), None), current: String::new(), state: state.clone(), learner: None };
        let fetched = Arc::new(AtomicBool::new(false));
        let fetched_f = fetched.clone();
        let state_chk = state.clone();
        let mut ticks = 0usize;

        one_battle_with(
            &file,
            arena::read_arena(&file).unwrap(),
            game::Region::Eu,
            RegionSource::Detected,
            &data,
            fetch::Options::default(),
            false,
            None,
            Some(&relay),
            None,
            &[],
            &state,
            &data,
            &mut settle,
            move || {
                ticks += 1;
                let ready = state_chk.lock().unwrap().battle.as_ref().and_then(|b| serde_json::from_str::<serde_json::Value>(b).ok()).is_some_and(|v| enemy(&v, "Enemy1")["status"] == "ready");
                ready || ticks > 20
            },
            fetch::Clients::new().unwrap(),
            move |_clients, _region, plan, _opts, tx, refresh| {
                let fetched_f = fetched_f.clone();
                async move {
                    if !refresh {
                        fetched_f.store(true, Ordering::Release);
                    }
                    for (i, p) in plan.players.iter().enumerate().filter(|(i, _)| plan.need_stats[*i]) {
                        let mut p = p.clone();
                        p.status = fetch::Status::Ready;
                        drop(tx.send((i, fetch::Update::Stats(p), refresh)));
                    }
                }
            },
        )
        .await
        .unwrap();

        assert!(fetched.load(Ordering::Acquire));
        assert!(accepted.load(Ordering::Acquire) >= 1, "the EU battle did not ask the cache");
        // a cache that hung up at once is a failed call, not a slow one
        assert!(!relay.hedge_resting());
        assert!(!relay.resting());

        srv.abort();
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn junction_at_live_log_refuses_logging_while_battle_radar_keeps_working() {
        let root = std::env::temp_dir().join(format!("potato-radar-live-log-junc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let _clean = CleanDir(root.clone());
        let (data, outside, outside_ops) = (root.join("data"), root.join("outside"), root.join("outside-ops"));
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::create_dir_all(&outside_ops).unwrap();
        let live_log = data.join("live-log");
        let live_log_ops = data.join("live-log-ops");
        radar_core::own::junction(&live_log, &outside).unwrap();
        radar_core::own::junction(&live_log_ops, &outside_ops).unwrap();

        assert!(check_log_dir(&data, &live_log_ops.join("20261218_040000.jsonl")).is_err());
        assert_eq!(std::fs::read_dir(&outside_ops).unwrap().count(), 0);

        std::fs::write(data.join("expected.json"), r#"{"data":{"3248404240":{"average_damage_dealt":50000.0,"average_frags":0.8,"win_rate":50.0}}}"#).unwrap();
        let file = data.join("tempArenaInfo.json");
        std::fs::write(
            &file,
            r#"{"clientVersionFromXml":"15,11,0,1","vehicles":[{"id":1,"name":"Ally1","relation":0,"shipId":3248404240},{"id":2,"name":"Enemy1","relation":2,"shipId":3248404240}],"matchGroup":"pvp","playersPerTeam":12,"dateTime":"18.12.2026 04:00:00"}"#,
        )
        .unwrap();
        write_test_roster_files(&data, &[(1, 500_001_001, "Ally1"), (2, 500_002_001, "Enemy1")]);

        let state = Arc::new(Mutex::new(Served::default()));
        let mut settle = Settle { settler: Settler::new(live_log.clone(), data.join("no-replays"), None), current: String::new(), state: state.clone(), learner: None };
        let state_chk = state.clone();
        let mut ticks = 0usize;

        let region = one_battle_with(
            &file,
            arena::read_arena(&file).unwrap(),
            game::Region::Asia,
            RegionSource::Detected,
            &data,
            fetch::Options::default(),
            false,
            None,
            None,
            None,
            &[],
            &state,
            &live_log,
            &mut settle,
            move || {
                ticks += 1;
                let ready = state_chk.lock().unwrap().battle.as_ref().and_then(|b| serde_json::from_str::<serde_json::Value>(b).ok()).is_some_and(|v| enemy(&v, "Enemy1")["status"] == "ready");
                ready || ticks > 20
            },
            fetch::Clients::new().unwrap(),
            move |_clients, _region, plan, _opts, tx, refresh| async move {
                for (i, p) in plan.players.iter().enumerate().filter(|(i, _)| plan.need_stats[*i]) {
                    let mut p = p.clone();
                    p.status = fetch::Status::Ready;
                    drop(tx.send((i, fetch::Update::Stats(p), refresh)));
                }
            },
        )
        .await
        .unwrap();

        assert_eq!(region, game::Region::Asia);
        let battle: serde_json::Value = serde_json::from_str(state.lock().unwrap().battle.as_ref().unwrap()).unwrap();
        assert_eq!(enemy(&battle, "Enemy1")["status"], "ready");
        assert!(battle["win"]["margin"].as_f64().is_some_and(f64::is_finite));
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);
    }

    #[test]
    fn write_log_does_not_overwrite_hard_links_or_leave_tmp_on_error() {
        let dir = std::env::temp_dir().join(format!("potato-radar-write-log-hl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (outside, logs) = (dir.join("outside"), dir.join("logs"));
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::create_dir_all(&logs).unwrap();

        let victim_tmp = outside.join("victim_tmp.txt");
        let victim_log = outside.join("victim_log.txt");
        std::fs::write(&victim_tmp, b"untouched-tmp").unwrap();
        std::fs::write(&victim_log, b"untouched-log").unwrap();

        let log_path = logs.join("20261218_040000.jsonl");
        let fixed_tmp = logs.join("20261218_040000.tmp");
        std::fs::hard_link(&victim_tmp, &fixed_tmp).unwrap();
        std::fs::hard_link(&victim_log, &log_path).unwrap();

        let mut log = write_log(&log_path, "{\"win\":1}", "null", &[], &serde_json::Value::Null).unwrap();
        writeln!(log, "{{\"clock\":1}}").unwrap();
        drop(log);

        assert_eq!(std::fs::read(&victim_tmp).unwrap(), b"untouched-tmp");
        assert_eq!(std::fs::read(&fixed_tmp).unwrap(), b"untouched-tmp");
        assert_eq!(std::fs::read(&victim_log).unwrap(), b"untouched-log");
        assert_eq!(std::fs::read_to_string(&log_path).unwrap(), "{\"battle\":{\"win\":1},\"seats\":null}\n{\"clock\":1}\n");

        let blocked = logs.join("blocked.jsonl");
        std::fs::create_dir(&blocked).unwrap();
        assert!(write_log(&blocked, "{\"win\":1}", "null", &[], &serde_json::Value::Null).is_err());
        let leftover_tmps: Vec<_> = std::fs::read_dir(&logs).unwrap().filter_map(Result::ok).filter(|e| e.file_name().to_string_lossy().ends_with(".tmp") && e.path() != fixed_tmp).collect();
        assert!(leftover_tmps.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn slow_refresh_blocks_full_and_ranked_until_done() {
        let _guard = UNRECORDED_LOG_LOCK.lock().await;
        let dir = std::env::temp_dir().join(format!("potato-radar-p11-refresh-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let file = dir.join("tempArenaInfo.json");
        std::fs::write(&file, r#"{"vehicles":[{"id":1,"name":"Alice","relation":0,"shipId":3248404240}],"matchGroup":"ranked","playersPerTeam":7,"dateTime":"19.12.2026 12:00:00"}"#).unwrap();
        let expected_path = dir.join("expected.json");
        std::fs::write(&expected_path, r#"{"data":{"3248404240":{"average_damage_dealt":50000.0,"average_frags":0.8,"win_rate":50.0}}}"#).unwrap();

        let region = game::Region::Asia;
        let noapi = fetch::Options { karma: false, yuyuko: false, mode: plan_a::Mode::NoApi };
        let fought = fetch::Combat { battles: 100, wins: 55, damage: 5_000_000, frags: 80, ..Default::default() };
        let mut cache = cache::PlayerCache::load(Some(dir.join("players.json")));
        let p_cached = fetch::RawPlayer {
            account_id: Some("101".into()),
            status: fetch::Status::Ready,
            overall: fought,
            ships: HashMap::from([("3248404240".into(), fought)]),
            ..fetch::RawPlayer::new("Alice")
        };
        let init_plan = cache.plan(region, &["Alice".into()], noapi, cache::KEEP_SECS);
        cache.store(region, &init_plan, &[p_cached], noapi, true);
        cache.merge_save().unwrap();

        let release_refresh = Arc::new(tokio::sync::Notify::new());
        let refresh_started = Arc::new(tokio::sync::Notify::new());
        let requests = Arc::new(Mutex::new(Vec::<String>::new()));

        let mut http = radar_core::api::Http::new(radar_core::api::ApiConfig { spacing: Duration::ZERO, retry_attempts: 0, ..Default::default() }).unwrap();
        let reqs_c = requests.clone();
        http.answer = Some(Arc::new(move |url: &str| {
            reqs_c.lock().unwrap().push(url.to_string());
            if url.contains("seasons/") {
                return (Duration::ZERO, Some(serde_json::json!({"status": "ok", "data": {}})));
            }
            if url.contains("/ships/pvp_solo/") || url.contains("/ships/rank_solo/") {
                return (Duration::ZERO, Some(serde_json::json!({"status": "ok", "data": {"101": {"statistics": {}}}})));
            }
            if url.contains("/clans/") {
                return (Duration::ZERO, Some(serde_json::json!({"status": "ok", "data": {"clan_id": null}})));
            }
            (
                Duration::ZERO,
                Some(serde_json::json!({"status": "ok", "data": {"101": {"statistics": {
                    "pvp": {"battles_count": 120, "wins": 65},
                    "pvp_solo": {"battles_count": 100, "wins": 55, "damage_dealt": 5_000_000, "original_exp": 100_000},
                    "rank_solo": {"battles_count": 10, "wins": 6, "damage_dealt": 600_000, "original_exp": 12_000},
                    "basic": {"created_at": 1_700_000_000, "karma": 9}
                }}}})),
            )
        }));
        let mut clients = fetch::Clients::new().unwrap();
        clients.vortex = http.clone();
        clients.wg = http.clone();
        clients.yuyuko = http.clone();
        clients.clans = http;
        let state = Arc::new(Mutex::new(Served::default()));
        let mut settle = Settle { settler: Settler::new(dir.clone(), dir.join("no-replays"), None), current: String::new(), state: state.clone(), learner: None };
        let arena = arena::read_arena(&file).unwrap();
        let full = fetch::Options { karma: true, yuyuko: false, mode: plan_a::Mode::Full };

        let rel_c = release_refresh.clone();
        let started_c = refresh_started.clone();
        let log_dir = dir.join("live-log");
        let battle_fut = one_battle_with(
            &file,
            arena,
            region,
            RegionSource::Detected,
            &dir,
            full,
            false,
            None,
            None,
            None,
            &[],
            &state,
            &log_dir,
            &mut settle,
            || false,
            clients,
            move |clients, region, plan, opts, tx, refresh| {
                let rel = rel_c.clone();
                let started = started_c.clone();
                async move {
                    if refresh {
                        started.notify_one();
                        rel.notified().await;
                        // Populate deep & clan from refresh via vortex so Full & Ranked reuse it.
                        let _ = clients.vortex.wg_json("https://vortex.worldofwarships.asia/api/accounts/101/").await;
                        let fresh = fetch::RawPlayer {
                            account_id: Some("101".into()),
                            status: fetch::Status::Ready,
                            overall: fought,
                            karma: Some(9),
                            deep: Some(fetch::DeepStats::default()),
                            clan: Some(fetch::PlayerClan::default()),
                            ..fetch::RawPlayer::new("Alice")
                        };
                        drop(tx.send((0, fetch::Update::Stats(fresh), true)));
                    } else {
                        fetch::fetch_opening(&clients, region, &plan, opts, clients.refresh_stats(), |i, u| drop(tx.send((i, u, false)))).await;
                    }
                }
            },
        );
        let driver = async {
            refresh_started.notified().await;
            tokio::time::sleep(Duration::from_millis(650)).await;
            // While refresh is still blocked, neither Full nor Ranked may have fired yet!
            {
                let sent = requests.lock().unwrap();
                assert!(!sent.iter().any(|u| u.contains("/clans/") || u.contains("seasons/") || u.contains("/ships/rank_solo/")), "Full/Ranked fired before refresh finished: {sent:?}");
            }
            release_refresh.notify_one();
        };
        let (res, ()) = tokio::join!(battle_fut, driver);
        res.unwrap();
        let sent = requests.lock().unwrap().clone();
        // Ranked fired once after refresh finished; Full did not re-ask /101/clans/ because refresh already filled deep + clan!
        assert_eq!(sent.iter().filter(|u| u.contains("/ships/rank_solo/")).count(), 1, "Ranked should start once: {sent:?}");
        assert_eq!(sent.iter().filter(|u| u.contains("/clans/")).count(), 0, "Full must not re-fetch clan already filled by refresh: {sent:?}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn failed_refresh_keeps_cached_stats_and_age_without_marking_extras() {
        let _guard = UNRECORDED_LOG_LOCK.lock().await;
        let dir = std::env::temp_dir().join(format!("potato-radar-p11-failref-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let file = dir.join("tempArenaInfo.json");
        std::fs::write(&file, r#"{"vehicles":[{"id":1,"name":"Bob","relation":0,"shipId":3248404240}],"matchGroup":"pvp","playersPerTeam":12,"dateTime":"19.12.2026 12:00:00"}"#).unwrap();
        let expected_path = dir.join("expected.json");
        std::fs::write(&expected_path, r#"{"data":{"3248404240":{"average_damage_dealt":50000.0,"average_frags":0.8,"win_rate":50.0}}}"#).unwrap();

        let region = game::Region::Asia;
        let no_karma = fetch::Options { karma: false, yuyuko: false, mode: plan_a::Mode::NoApi };
        let fought = fetch::Combat { battles: 88, wins: 44, damage: 4_400_000, frags: 70, ..Default::default() };
        let cache_file = dir.join("players.json");
        let mut cache = cache::PlayerCache::load(Some(cache_file.clone()));
        let p_cached = fetch::RawPlayer {
            account_id: Some("202".into()),
            status: fetch::Status::Ready,
            overall: fought,
            ships: HashMap::from([("3248404240".into(), fought)]),
            ..fetch::RawPlayer::new("Bob")
        };
        let init_plan = cache.plan(region, &["Bob".into()], no_karma, cache::KEEP_SECS);
        cache.store(region, &init_plan, &[p_cached], no_karma, true);
        cache.backdate(region, "Bob", 3600);
        cache.merge_save().unwrap();
        let before_json: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&cache_file).unwrap()).unwrap();
        let before_at = before_json["asia:bob"]["at"].as_u64().unwrap();

        let mut http = radar_core::api::Http::new(radar_core::api::ApiConfig { spacing: Duration::ZERO, retry_attempts: 0, ..Default::default() }).unwrap();
        http.answer = Some(Arc::new(|_| (Duration::ZERO, None)));
        let mut clients = fetch::Clients::new().unwrap();
        clients.vortex = http.clone();
        clients.wg = http.clone();
        clients.yuyuko = http.clone();
        clients.clans = http;
        let state = Arc::new(Mutex::new(Served::default()));
        let mut settle = Settle { settler: Settler::new(dir.clone(), dir.join("no-replays"), None), current: String::new(), state: state.clone(), learner: None };
        let arena = arena::read_arena(&file).unwrap();
        let with_karma = fetch::Options { karma: true, yuyuko: false, mode: plan_a::Mode::NoApi };

        one_battle_with(
            &file,
            arena,
            region,
            RegionSource::Detected,
            &dir,
            with_karma,
            false,
            None,
            None,
            None,
            &[],
            &state,
            &dir.join("live-log"),
            &mut settle,
            || false,
            clients,
            |clients, region, plan, opts, tx, refresh| async move {
                if !refresh {
                    fetch::fetch_opening(&clients, region, &plan, opts, clients.refresh_stats(), |i, u| drop(tx.send((i, u, false)))).await;
                } else {
                    fetch::fetch_progressive(&clients, region, &plan, opts, |i, u| drop(tx.send((i, u, true)))).await;
                }
            },
        )
        .await
        .unwrap();

        let after_json: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&cache_file).unwrap()).unwrap();
        assert_eq!(after_json["asia:bob"]["at"].as_u64().unwrap(), before_at, "failed refresh must not reset cached age");
        assert!(!after_json["asia:bob"]["karma"].as_bool().unwrap(), "cancelled opening extras + failed refresh must not falsely mark karma fetched");
        assert_eq!(after_json["asia:bob"]["player"]["overall"]["battles"].as_u64().unwrap(), 88);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn clan_update_does_not_decrement_refresh_count_and_full_waits_for_clan() {
        let _guard = UNRECORDED_LOG_LOCK.lock().await;
        let dir = std::env::temp_dir().join(format!("potato-radar-p12b-clan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let file = dir.join("tempArenaInfo.json");
        std::fs::write(&file, r#"{"vehicles":[{"id":1,"name":"Carol","relation":0,"shipId":3248404240}],"matchGroup":"pvp","playersPerTeam":12,"dateTime":"19.12.2026 12:00:00"}"#).unwrap();
        std::fs::write(dir.join("expected.json"), r#"{"data":{"3248404240":{"average_damage_dealt":50000.0,"average_frags":0.8,"win_rate":50.0}}}"#).unwrap();

        let region = game::Region::Asia;
        let noapi = fetch::Options { karma: false, yuyuko: false, mode: plan_a::Mode::NoApi };
        let fought = fetch::Combat { battles: 100, wins: 50, damage: 5_000_000, frags: 80, ..Default::default() };
        let mut cache = cache::PlayerCache::load(Some(dir.join("players.json")));
        let p_cached = fetch::RawPlayer {
            account_id: Some("303".into()),
            status: fetch::Status::Ready,
            overall: fought,
            ships: HashMap::from([("3248404240".into(), fought)]),
            ..fetch::RawPlayer::new("Carol")
        };
        let init_plan = cache.plan(region, &["Carol".into()], noapi, cache::KEEP_SECS);
        cache.store(region, &init_plan, &[p_cached], noapi, true);
        cache.merge_save().unwrap();

        let release_clan = Arc::new(tokio::sync::Notify::new());
        let stats_sent = Arc::new(tokio::sync::Notify::new());
        let requests = Arc::new(Mutex::new(Vec::<String>::new()));

        let mut http = radar_core::api::Http::new(radar_core::api::ApiConfig { spacing: Duration::ZERO, retry_attempts: 0, ..Default::default() }).unwrap();
        let reqs_c = requests.clone();
        http.answer = Some(Arc::new(move |url: &str| {
            reqs_c.lock().unwrap().push(url.to_string());
            if url.contains("claninfo/") {
                return (
                    Duration::ZERO,
                    Some(serde_json::json!({"clanview": {"clan": {"tag": "TAG"}, "wows_ladder": {"league": 1, "division": 1, "public_rating": 1500}}})),
                );
            }
            (Duration::ZERO, Some(serde_json::json!({"status": "ok", "data": {}})))
        }));
        let mut clients = fetch::Clients::new().unwrap();
        clients.vortex = http.clone();
        clients.wg = http.clone();
        clients.yuyuko = http.clone();
        clients.clans = http;

        let state = Arc::new(Mutex::new(Served::default()));
        let mut settle = Settle { settler: Settler::new(dir.clone(), dir.join("no-replays"), None), current: String::new(), state: state.clone(), learner: None };
        let arena = arena::read_arena(&file).unwrap();
        let full = fetch::Options { karma: false, yuyuko: false, mode: plan_a::Mode::Full };
        let log_dir = dir.join("live-log");

        let rel_c = release_clan.clone();
        let sent_c = stats_sent.clone();
        let battle_fut = one_battle_with(
            &file,
            arena,
            region,
            RegionSource::Detected,
            &dir,
            full,
            false,
            None,
            None,
            None,
            &[],
            &state,
            &log_dir,
            &mut settle,
            || false,
            clients,
            move |_clients, _region, _plan, _opts, tx, refresh| {
                let rel = rel_c.clone();
                let sent = sent_c.clone();
                async move {
                    if refresh {
                        // Send a Clan update BEFORE Stats: must NOT decrement `refreshing`!
                        drop(tx.send((0, fetch::Update::Clan { account_id: "303".into(), clan: fetch::PlayerClan { clan_id: Some(777), tag: Some("TAG".into()), ..Default::default() } }, true)));
                        let fresh = fetch::RawPlayer {
                            account_id: Some("303".into()),
                            status: fetch::Status::Ready,
                            overall: fought,
                            deep: Some(fetch::DeepStats::default()),
                            ..fetch::RawPlayer::new("Carol")
                        };
                        drop(tx.send((0, fetch::Update::Stats(fresh), true)));
                        sent.notify_one();
                        // Keep lookup task alive until driver checks Full has not started prematurely.
                        rel.notified().await;
                        drop(tx.send((0, fetch::Update::Clan { account_id: "303".into(), clan: fetch::PlayerClan { clan_id: Some(777), tag: Some("TAG".into()), ..Default::default() } }, true)));
                    }
                }
            },
        );
        let driver = async {
            stats_sent.notified().await;
            tokio::time::sleep(Duration::from_millis(650)).await;
            // Lookup task is still running for clan -> Full must wait instead of retrying /303/clans/!
            let sent = requests.lock().unwrap().clone();
            assert!(!sent.iter().any(|u| u.contains("/clans/") || u.contains("claninfo/")), "Full fired before lookup task finished: {sent:?}");
            release_clan.notify_one();
        };
        let (res, ()) = tokio::join!(battle_fut, driver);
        res.unwrap();
        let sent = requests.lock().unwrap().clone();
        assert!(!sent.iter().any(|u| u.contains("/303/clans/")), "Full must not re-ask clan already delivered: {sent:?}");
        assert!(sent.iter().any(|u| u.contains("clanbase/777/claninfo/")), "Full should fetch ladder for delivered clan: {sent:?}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn late_clan_cannot_cross_urgent_account_replacement() {
        let mut p = fetch::RawPlayer {
            account_id: Some("9003".into()),
            status: fetch::Status::Ready,
            ..fetch::RawPlayer::new("Replaced")
        };
        // Late clan for old account 2003 must be ignored.
        p.apply(fetch::Update::Clan {
            account_id: "2003".into(),
            clan: fetch::PlayerClan { clan_id: Some(111), tag: Some("OLD".into()), ..Default::default() },
        });
        assert!(p.clan.is_none(), "stale account 2003 clan must not apply to account 9003");
        // Matching account 9003 applies cleanly.
        p.apply(fetch::Update::Clan {
            account_id: "9003".into(),
            clan: fetch::PlayerClan { clan_id: Some(222), tag: Some("NEW".into()), ..Default::default() },
        });
        assert_eq!(p.clan.as_ref().and_then(|c| c.clan_id), Some(222));
    }

    #[tokio::test]
    async fn late_vortex_clan_is_uploaded_with_existing_ticket() {
        let dir = std::env::temp_dir().join(format!("potato-radar-p12b-upload-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let sink = Some(Arc::new(Mutex::new(relay::Sink::default())));
        let mut ticket = Some("ticket-1".to_string());
        let mut late: Option<tokio::task::JoinHandle<Option<relay::Answer>>> = None;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let uploaded = Arc::new(Mutex::new(Vec::<String>::new()));
        let up_c = uploaded.clone();
        let srv = tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let (mut s, _) = listener.accept().await.unwrap();
            let mut req = Vec::new();
            let mut buf = [0u8; 4096];
            let head_end = loop {
                let n = s.read(&mut buf).await.unwrap();
                req.extend_from_slice(&buf[..n]);
                if let Some(p) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                    break p + 4;
                }
            };
            let head = String::from_utf8_lossy(&req[..head_end]).to_ascii_lowercase();
            let len: usize = head.lines().find_map(|l| l.strip_prefix("content-length:")).map_or(0, |v| v.trim().parse().unwrap());
            while req.len() < head_end + len {
                let n = s.read(&mut buf).await.unwrap();
                req.extend_from_slice(&buf[..n]);
            }
            let plain = relay::gunzip_for_test(&req[head_end..head_end + len]).unwrap();
            up_c.lock().unwrap().push(String::from_utf8(plain).unwrap());
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}").await;
        });

        std::fs::write(dir.join(relay::PLACE_FILE), serde_json::json!({"urls": [format!("http://{addr}")], "ca": "", "issued": 1, "public": false}).to_string()).unwrap();
        std::fs::write(dir.join("relay-key.txt"), "1.secret\n").unwrap();
        let relay = Arc::new(Relay::new_plain_for_test(&dir).unwrap());

        {
            let mut s = sink.as_ref().unwrap().lock().unwrap();
            s.clans.push((101, fetch::PlayerClan { clan_id: Some(555), tag: Some("LATE".into()), ..Default::default() }));
        }
        send_up(Some(&relay), &mut ticket, &mut late, &sink, true).await;

        tokio::time::timeout(Duration::from_secs(2), srv).await.unwrap().unwrap();
        let bodies = uploaded.lock().unwrap().clone();
        assert_eq!(bodies.len(), 1);
        assert!(bodies[0].contains("ticket-1") && bodies[0].contains("LATE") && bodies[0].contains("555"), "late clan should upload with existing ticket: {bodies:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn slow_tables_do_not_hold_prebattle_or_live_feed() {
        let _guard = UNRECORDED_LOG_LOCK.lock().await;
        let dir = std::env::temp_dir().join(format!("potato-radar-p12a-live-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let defs_dir = models_dir(&dir).join("defs");
        std::fs::create_dir_all(&defs_dir).unwrap();

        // Minimal entity defs + temp.wowsreplay with base + roster packets so LiveFeed opens and emits a frame.
        std::fs::write(
            defs_dir.join("15_99_0.json"),
            serde_json::json!({
                "version": "15_99_0",
                "types": [],
                "entities": [{"name": "Avatar", "client": [], "internal": [], "base": [], "methods": []}],
                "hooks": {},
                "players": {"player": {"0": "id", "1": "accountDBID", "2": "teamId", "3": "maxHealth", "4": "avatarId"}, "bot": {}, "observer": {}}
            })
            .to_string(),
        )
        .unwrap();
        let make_pkt = |kind: u32, clock: f32, payload: &[u8]| {
            let mut out = Vec::with_capacity(12 + payload.len());
            out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            out.extend_from_slice(&kind.to_le_bytes());
            out.extend_from_slice(&clock.to_le_bytes());
            out.extend_from_slice(payload);
            out
        };
        let mut base = Vec::new();
        base.extend_from_slice(&10i32.to_le_bytes());
        base.extend_from_slice(&0i16.to_le_bytes());
        base.extend_from_slice(&0u32.to_le_bytes());
        // Minimal pickle list of 2 players (identical to feed.rs test helper).
        let mut pickled = vec![b'('];
        for entries in [&[(0u8, 1i32), (1, 1), (2, 0), (3, 40_000), (4, 10)][..], &[(0, 2), (1, 2), (2, 1), (3, 40_000), (4, 20)][..]] {
            pickled.push(b'(');
            for &(k, v) in entries {
                pickled.extend_from_slice(&[b'(', b'K', k, b'J']);
                pickled.extend_from_slice(&v.to_le_bytes());
                pickled.push(b't');
            }
            pickled.push(b'l');
        }
        pickled.extend_from_slice(b"l.");
        let mut roster = vec![0u8; 9];
        roster.extend_from_slice(&0u32.to_le_bytes());
        roster.extend_from_slice(&(pickled.len() as u32).to_le_bytes());
        roster.extend_from_slice(&pickled);
        for empty in [b"].".as_slice(), b"].".as_slice()] {
            roster.extend_from_slice(&(empty.len() as u32).to_le_bytes());
            roster.extend_from_slice(empty);
        }
        let pkt = [make_pkt(0x0, 1.0, &base), make_pkt(live::lesta::ROSTER, 2.0, &roster)].concat();
        std::fs::write(dir.join("temp.wowsreplay"), &pkt).unwrap();

        let file = dir.join("tempArenaInfo.json");
        std::fs::write(
            &file,
            r#"{"vehicles":[{"id":1,"name":"Ally","relation":0,"shipId":3248404240},{"id":2,"name":"Enemy","relation":2,"shipId":1}],"matchGroup":"pvp","playersPerTeam":12,"clientVersionFromXml":"15,99,0,1"}"#,
        )
        .unwrap();
        let expected_path = dir.join("expected.json");
        std::fs::write(&expected_path, r#"{"data":{"3248404240":{"average_damage_dealt":50000.0,"average_frags":0.8,"win_rate":50.0}}}"#).unwrap();
        std::fs::File::options().write(true).open(&expected_path).unwrap().set_modified(SystemTime::now() - Duration::from_secs(2 * 86_400)).unwrap();

        let region = game::Region::Asia;
        let fought = fetch::Combat { battles: 100, wins: 55, damage: 5_000_000, frags: 80, ..Default::default() };
        let mut cache = cache::PlayerCache::load(Some(dir.join("players.json")));
        let opts = fetch::Options::default();
        let names = ["Ally".to_string(), "Enemy".to_string()];
        let plan = cache.plan(region, &names, opts, cache::KEEP_SECS);
        let rows = [
            fetch::RawPlayer { account_id: Some("1".into()), status: fetch::Status::Ready, overall: fought, ships: HashMap::from([("3248404240".into(), fought)]), ..fetch::RawPlayer::new("Ally") },
            fetch::RawPlayer { account_id: Some("2".into()), status: fetch::Status::Ready, overall: fought, ships: HashMap::from([("1".into(), fought)]), ..fetch::RawPlayer::new("Enemy") },
        ];
        cache.store(region, &plan, &rows, opts, true);
        cache.save().unwrap();

        let mut clients = fetch::Clients::new().unwrap();
        // Both ship encyclopedia and expected-values download hang for 600s!
        clients.wg.answer = Some(Arc::new(|_| (Duration::from_secs(600), None)));

        let state = Arc::new(Mutex::new(Served::default()));
        let mut settle = Settle { settler: Settler::new(dir.clone(), dir.join("no-replays"), None), current: String::new(), state: state.clone(), learner: None };
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_c = stop.clone();
        let state_w = state.clone();

        let log_dir = dir.join("live-log");
        let battle_fut = one_battle_with(
            &file,
            arena::read_arena(&file).unwrap(),
            region,
            RegionSource::Detected,
            &dir,
            opts,
            false,
            None,
            None,
            None,
            &[],
            &state,
            &log_dir,
            &mut settle,
            move || stop_c.load(std::sync::atomic::Ordering::Acquire),
            clients,
            |_clients, _region, _plan, _opts, _tx, _refresh| async {},
        );
        let observer = async {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
            loop {
                let done = {
                    let s = state_w.lock().unwrap();
                    let ready_win = s.battle.as_deref().and_then(|b| serde_json::from_str::<serde_json::Value>(b).ok()).is_some_and(|v| {
                        v["pending"] == serde_json::json!([]) && v["win"]["margin"].as_f64().is_some_and(f64::is_finite)
                    });
                    ready_win && !s.live.is_empty()
                };
                if done {
                    stop.store(true, std::sync::atomic::Ordering::Release);
                    break;
                }
                assert!(tokio::time::Instant::now() < deadline, "prebattle win or live frame blocked by slow tables");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        let (res, ()) = tokio::join!(battle_fut, observer);
        res.unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn ship_and_expected_updates_apply_independently_and_cancel_on_new_battle() {
        let _guard = UNRECORDED_LOG_LOCK.lock().await;
        let dir = std::env::temp_dir().join(format!("potato-radar-p12a-indep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let file = dir.join("tempArenaInfo.json");
        std::fs::write(&file, r#"{"vehicles":[{"id":1,"name":"Ally","relation":0,"shipId":3248404240},{"id":2,"name":"Enemy","relation":2,"shipId":999999}],"matchGroup":"pvp"}"#).unwrap();
        let expected_path = dir.join("expected.json");
        std::fs::write(&expected_path, r#"{"data":{"3248404240":{"average_damage_dealt":50000.0,"average_frags":0.8,"win_rate":50.0}}}"#).unwrap();
        std::fs::File::options().write(true).open(&expected_path).unwrap().set_modified(SystemTime::now() - Duration::from_secs(2 * 86_400)).unwrap();

        let region = game::Region::Asia;
        let fought = fetch::Combat { battles: 100, wins: 50, damage: 5_000_000, frags: 80, ..Default::default() };
        let mut cache = cache::PlayerCache::load(Some(dir.join("players.json")));
        let opts = fetch::Options::default();
        let names = ["Ally".to_string(), "Enemy".to_string()];
        let plan = cache.plan(region, &names, opts, cache::KEEP_SECS);
        let rows = [
            fetch::RawPlayer { account_id: Some("1".into()), status: fetch::Status::Ready, overall: fought, ships: HashMap::from([("3248404240".into(), fought)]), ..fetch::RawPlayer::new("Ally") },
            fetch::RawPlayer { account_id: Some("2".into()), status: fetch::Status::Ready, overall: fought, ships: HashMap::from([("999999".into(), fought)]), ..fetch::RawPlayer::new("Enemy") },
        ];
        cache.store(region, &plan, &rows, opts, true);
        cache.save().unwrap();

        // Case 1: Ship responds fast while expected hangs -> ship name updates without waiting for expected!
        {
            let mut clients = fetch::Clients::new().unwrap();
            clients.wg.answer = Some(Arc::new(|url: &str| {
                if url.contains("encyclopedia/ships") {
                    (
                        Duration::from_millis(50),
                        Some(serde_json::json!({"status": "ok", "data": {"999999": {"name": "TestShip", "tier": 10, "type": "Cruiser", "nation": "japan"}}})),
                    )
                } else {
                    (Duration::from_secs(600), None)
                }
            }));
            let state = Arc::new(Mutex::new(Served::default()));
            let mut settle = Settle { settler: Settler::new(dir.clone(), dir.join("no-replays"), None), current: String::new(), state: state.clone(), learner: None };
            let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let stop_c = stop.clone();
            let state_w = state.clone();
            let log_dir = dir.join("live-log-1");
            let battle_fut = one_battle_with(
                &file,
                arena::read_arena(&file).unwrap(),
                region,
                RegionSource::Detected,
                &dir,
                opts,
                false,
                None,
                None,
                None,
                &[],
                &state,
                &log_dir,
                &mut settle,
                move || stop_c.load(std::sync::atomic::Ordering::Acquire),
                clients,
                |_clients, _region, _plan, _opts, _tx, _refresh| async {},
            );
            let observer = async {
                let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
                loop {
                    let got = state_w
                        .lock()
                        .unwrap()
                        .battle
                        .as_deref()
                        .and_then(|b| serde_json::from_str::<serde_json::Value>(b).ok())
                        .is_some_and(|v| v["enemies"]["players"][0]["ship"]["name"] == "TestShip");
                    if got {
                        // Signal next battle: hanging expected task is cancelled immediately on return!
                        stop.store(true, std::sync::atomic::Ordering::Release);
                        break;
                    }
                    assert!(tokio::time::Instant::now() < deadline, "ship update waited on hanging expected");
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            };
            let (res, ()) = tokio::join!(battle_fut, observer);
            res.unwrap();
        }

        // Case 2: Expected responds fast while ship hangs -> new expected score applies without waiting for ship!
        {
            let _ = std::fs::remove_file(dir.join("ships-extra.json"));
            std::fs::File::options().write(true).open(&expected_path).unwrap().set_modified(SystemTime::now() - Duration::from_secs(2 * 86_400)).unwrap();
            let mut clients = fetch::Clients::new().unwrap();
            clients.wg.answer = Some(Arc::new(|url: &str| {
                if url.contains("expected") {
                    (
                        Duration::from_millis(50),
                        Some(serde_json::json!({"data": {
                            "3248404240": {"average_damage_dealt": 50000.0, "average_frags": 0.8, "win_rate": 50.0},
                            "999999": {"average_damage_dealt": 50000.0, "average_frags": 0.8, "win_rate": 50.0}
                        }})),
                    )
                } else {
                    (Duration::from_secs(600), None)
                }
            }));
            let state = Arc::new(Mutex::new(Served::default()));
            let mut settle = Settle { settler: Settler::new(dir.clone(), dir.join("no-replays"), None), current: String::new(), state: state.clone(), learner: None };
            let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let stop_c = stop.clone();
            let state_w = state.clone();
            let log_dir = dir.join("live-log-2");
            let battle_fut = one_battle_with(
                &file,
                arena::read_arena(&file).unwrap(),
                region,
                RegionSource::Detected,
                &dir,
                opts,
                false,
                None,
                None,
                None,
                &[],
                &state,
                &log_dir,
                &mut settle,
                move || stop_c.load(std::sync::atomic::Ordering::Acquire),
                clients,
                |_clients, _region, _plan, _opts, _tx, _refresh| async {},
            );
            let observer = async {
                let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
                loop {
                    let got = state_w
                        .lock()
                        .unwrap()
                        .battle
                        .as_deref()
                        .and_then(|b| serde_json::from_str::<serde_json::Value>(b).ok())
                        .is_some_and(|v| v["enemies"]["players"][0]["score"].is_number() && v["enemies"]["players"][0]["ship"]["name"] == "Unknown ship");
                    if got {
                        stop.store(true, std::sync::atomic::Ordering::Release);
                        break;
                    }
                    assert!(tokio::time::Instant::now() < deadline, "expected update waited on hanging ship");
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            };
            let (res, ()) = tokio::join!(battle_fut, observer);
            res.unwrap();
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ranked_rescore_updates_pr_with_new_expected_table() {
        let mut r = fetch::ranked::Ranked {
            rank_ships: Arc::new(HashMap::from([("1".into(), fetch::Combat { battles: 10, wins: 5, damage: 500_000, frags: 10, survived: 5 })])),
            ..Default::default()
        };
        let empty = expected::ExpectedMap::new();
        r.rescore(&empty);
        assert!(r.rank_pr.is_none());
        let exp1 = expected::ExpectedMap::from([("1".into(), expected::Expected { damage: 50_000.0, frags: 1.0, win_rate: 50.0 })]);
        r.rescore(&exp1);
        let pr1 = r.rank_pr.unwrap();
        assert!((pr1 - 1150.0).abs() < 1e-6);
        // Harder expected damage lowers PR when rescored with the new table.
        let exp2 = expected::ExpectedMap::from([("1".into(), expected::Expected { damage: 100_000.0, frags: 1.0, win_rate: 50.0 })]);
        r.rescore(&exp2);
        let pr2 = r.rank_pr.unwrap();
        assert!(pr2 < pr1, "pr2={pr2} should be < pr1={pr1}");
        assert!(r.eq.is_none());
    }

    #[tokio::test]
    async fn lesta_never_requests_wg_for_missing_ships() {
        let _guard = UNRECORDED_LOG_LOCK.lock().await;
        let dir = std::env::temp_dir().join(format!("potato-radar-p12a-lesta-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let file = dir.join("tempArenaInfo.json");
        std::fs::write(
            &file,
            r#"{"vehicles":[{"id":1,"name":"LestaPlayer","relation":0,"shipId":999888}],"matchGroup":"pvp","clientVersionFromXml":"25,11,0,1"}"#,
        )
        .unwrap();
        std::fs::write(dir.join("expected.json"), r#"{"data":{"3248404240":{"average_damage_dealt":50000.0,"average_frags":0.8,"win_rate":50.0}}}"#).unwrap();

        let wg_urls = Arc::new(Mutex::new(Vec::<String>::new()));
        let urls_c = wg_urls.clone();
        let mut clients = fetch::Clients::new().unwrap();
        clients.wg.answer = Some(Arc::new(move |url: &str| {
            urls_c.lock().unwrap().push(url.to_string());
            (Duration::ZERO, None)
        }));
        let state = Arc::new(Mutex::new(Served::default()));
        let mut settle = Settle { settler: Settler::new(dir.clone(), dir.join("no-replays"), None), current: String::new(), state: state.clone(), learner: None };
        let log_dir = dir.join("live-log");
        one_battle_with(
            &file,
            arena::read_arena(&file).unwrap(),
            game::Region::Ru,
            RegionSource::Detected,
            &dir,
            fetch::Options::default(),
            false,
            None,
            None,
            None,
            &[],
            &state,
            &log_dir,
            &mut settle,
            || true,
            clients,
            |_clients, _region, _plan, _opts, tx, refresh| async move {
                if !refresh {
                    let ready = fetch::RawPlayer { account_id: Some("500".into()), status: fetch::Status::Ready, ..fetch::RawPlayer::new("LestaPlayer") };
                    drop(tx.send((0, fetch::Update::Stats(ready), false)));
                }
            },
        )
        .await
        .unwrap();
        let urls = wg_urls.lock().unwrap().clone();
        assert!(!urls.iter().any(|u| u.contains("encyclopedia/ships")), "Lesta must never query WG encyclopedia: {urls:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn staggered_clan_updates_batch_into_one_relay_upload_when_lookups_settle() {
        let _guard = UNRECORDED_LOG_LOCK.lock().await;
        let dir = std::env::temp_dir().join(format!("potato-radar-p12b-batch-up-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let vehicles: Vec<String> = (1..=6).map(|i| format!(r#"{{"id":{i},"name":"P{i}","relation":{},"shipId":3248404240}}"#, if i == 1 { 0 } else if i <= 3 { 1 } else { 2 })).collect();
        let file = dir.join("tempArenaInfo.json");
        std::fs::write(&file, format!(r#"{{"vehicles":[{}],"matchGroup":"pvp","playersPerTeam":12,"dateTime":"19.12.2026 12:00:00"}}"#, vehicles.join(","))).unwrap();
        std::fs::write(dir.join("expected.json"), r#"{"data":{"3248404240":{"average_damage_dealt":50000.0,"average_frags":0.8,"win_rate":50.0}}}"#).unwrap();

        // Seed P1 in local cache so `relay::ids` is non-empty and `/v1/lookup` issues an upload ticket.
        let mut cache = cache::PlayerCache::load(Some(dir.join("players.json")));
        let fought = fetch::Combat { battles: 100, wins: 50, damage: 5_000_000, frags: 80, ..Default::default() };
        let seed_plan = cache.plan(game::Region::Asia, &["P1".into()], fetch::Options::default(), cache::KEEP_SECS);
        let p1_seed = fetch::RawPlayer {
            account_id: Some("1000".into()),
            status: fetch::Status::Ready,
            overall: fought,
            ships: HashMap::from([("3248404240".into(), fought)]),
            ..fetch::RawPlayer::new("P1")
        };
        cache.store(game::Region::Asia, &seed_plan, &[p1_seed], fetch::Options::default(), true);
        cache.save().unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let upload_clans = Arc::new(Mutex::new(Vec::<usize>::new()));
        let up_c = upload_clans.clone();
        let srv = tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            loop {
                let Ok((mut s, _)) = listener.accept().await else { break };
                let up_c = up_c.clone();
                tokio::spawn(async move {
                    let mut req = Vec::new();
                    let mut buf = [0u8; 4096];
                    let head_end = loop {
                        let Ok(n @ 1..) = s.read(&mut buf).await else { return };
                        req.extend_from_slice(&buf[..n]);
                        if let Some(p) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                            break p + 4;
                        }
                    };
                    let head = String::from_utf8_lossy(&req[..head_end]).to_ascii_lowercase();
                    let path = head.split_whitespace().nth(1).unwrap_or_default().to_string();
                    let len: usize = head.lines().find_map(|l| l.strip_prefix("content-length:")).map_or(0, |v| v.trim().parse().unwrap());
                    while req.len() < head_end + len {
                        let Ok(n @ 1..) = s.read(&mut buf).await else { return };
                        req.extend_from_slice(&buf[..n]);
                    }
                    if path == "/v1/lookup" {
                        let ans = r#"{"accounts":[],"clans_of":[],"ladders":[],"ticket":"t-batch","tasks":[]}"#;
                        let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{ans}", ans.len());
                        let _ = s.write_all(resp.as_bytes()).await;
                    } else if path == "/v1/upload" {
                        let plain = relay::gunzip_for_test(&req[head_end..head_end + len]).unwrap();
                        let v: serde_json::Value = serde_json::from_slice(&plain).unwrap();
                        let n_clans = v["clans_of"].as_array().map_or(0, Vec::len);
                        up_c.lock().unwrap().push(n_clans);
                        let _ = s.write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
                    } else {
                        let _ = s.write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
                    }
                });
            }
        });

        std::fs::write(dir.join(relay::PLACE_FILE), serde_json::json!({"urls": [format!("http://{addr}")], "ca": "", "issued": 1, "public": false}).to_string()).unwrap();
        std::fs::write(dir.join("relay-key.txt"), "1.secret\n").unwrap();
        let relay = Arc::new(Relay::new_plain_for_test(&dir).unwrap());

        let mut http = radar_core::api::Http::new(radar_core::api::ApiConfig { spacing: Duration::ZERO, retry_attempts: 0, ..Default::default() }).unwrap();
        http.answer = Some(Arc::new(|url: &str| {
            if url.contains("claninfo/") {
                return (
                    Duration::ZERO,
                    Some(serde_json::json!({"clanview": {"clan": {"tag": "TAG"}, "wows_ladder": {"league": 1, "division": 1, "public_rating": 1500}}})),
                );
            }
            (Duration::ZERO, Some(serde_json::json!({"status": "ok", "data": {}})))
        }));
        let mut clients = fetch::Clients::new().unwrap();
        clients.vortex = http.clone();
        clients.wg = http.clone();
        clients.yuyuko = http.clone();
        clients.clans = http;

        let state = Arc::new(Mutex::new(Served::default()));
        let mut settle = Settle { settler: Settler::new(dir.clone(), dir.join("no-replays"), None), current: String::new(), state: state.clone(), learner: None };
        let log_dir = dir.join("live-log");
        let full = fetch::Options { karma: false, yuyuko: false, mode: plan_a::Mode::Full };

        one_battle_with(
            &file,
            arena::read_arena(&file).unwrap(),
            game::Region::Asia,
            RegionSource::Detected,
            &dir,
            full,
            false,
            None,
            Some(&relay),
            None,
            &[],
            &state,
            &log_dir,
            &mut settle,
            || false,
            clients,
            |clients, _region, plan, _opts, tx, refresh| async move {
                if refresh {
                    for (i, p) in plan.players.iter().enumerate().filter(|(i, _)| plan.need_stats[*i]) {
                        let ready = fetch::RawPlayer {
                            account_id: Some((1000 + i).to_string()),
                            status: fetch::Status::Ready,
                            deep: Some(fetch::DeepStats::default()),
                            clan: Some(fetch::PlayerClan::default()),
                            ..p.clone()
                        };
                        drop(tx.send((i, fetch::Update::Stats(ready), true)));
                    }
                    return;
                }
                // Cold players P2..P6 stats arrive immediately.
                for (i, p) in plan.players.iter().enumerate().filter(|(i, _)| plan.need_stats[*i]) {
                    let ready = fetch::RawPlayer {
                        account_id: Some((1000 + i).to_string()),
                        status: fetch::Status::Ready,
                        deep: Some(fetch::DeepStats::default()),
                        ..p.clone()
                    };
                    drop(tx.send((i, fetch::Update::Stats(ready), false)));
                }
                // Clans trickle in across multiple 500ms loop ticks while this lookup task stays alive.
                for i in (0..plan.players.len()).filter(|i| plan.need_stats[*i]) {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    let clan = fetch::PlayerClan { clan_id: Some(700 + i as i64), tag: Some(format!("C{i}")), ..Default::default() };
                    if let Some(sink) = &clients.sink {
                        sink.lock().unwrap().clans.push((1000 + i as u64, clan.clone()));
                    }
                    drop(tx.send((i, fetch::Update::Clan { account_id: (1000 + i).to_string(), clan }, false)));
                }
            },
        )
        .await
        .unwrap();

        // Wait briefly for the spawned upload task to hit the mock server.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while upload_clans.lock().unwrap().is_empty() && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        srv.abort();
        let batches = upload_clans.lock().unwrap().clone();
        // All 5 staggered clans must be uploaded together in a single batch (not 5 separate /v1/upload calls)!
        assert_eq!(batches, vec![5], "expected staggered clans to batch into 1 upload of 5, got {batches:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn late_clan_and_table_updates_preserve_cached_stats_age() {
        let _guard = UNRECORDED_LOG_LOCK.lock().await;
        let dir = std::env::temp_dir().join(format!("potato-radar-m1-age-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let _clean = CleanDir(dir.clone());
        std::fs::create_dir_all(&dir).unwrap();

        let file = dir.join("tempArenaInfo.json");
        std::fs::write(
            &file,
            r#"{"clientVersionFromXml":"15,11,0,1","vehicles":[{"id":1,"name":"ColdP","relation":0,"shipId":3248404240},{"id":2,"name":"FreshP","relation":2,"shipId":3248404240}],"matchGroup":"pvp","playersPerTeam":12,"dateTime":"19.12.2026 12:00:00"}"#,
        )
        .unwrap();
        write_test_roster_files(&dir, &[(1, 2_000_003_001, "ColdP"), (2, 2_000_003_002, "FreshP")]);
        let expected_path = dir.join("expected.json");
        std::fs::write(&expected_path, r#"{"data":{"3248404240":{"average_damage_dealt":50000.0,"average_frags":0.8,"win_rate":50.0}}}"#).unwrap();
        std::fs::File::options().write(true).open(&expected_path).unwrap().set_modified(SystemTime::now() - Duration::from_secs(2 * 86_400)).unwrap();

        let fresh_stats = serde_json::json!({
            "account": {"hidden": false, "pvp": {"battles": 500, "wins": 300, "damage": 30_000_000, "frags": 500, "survived": 200}, "solo": {"battles": 400, "wins": 240, "damage": 24_000_000, "frags": 400, "survived": 160}, "karma": 3, "base_xp": null, "deep": serde_json::to_value(fetch::DeepStats { has_pvp: true, pvp_battles: 500, ..Default::default() }).unwrap()},
            "ships": {"3248404240": {"battles": 500, "wins": 300, "damage": 30_000_000, "frags": 500, "survived": 200}}
        });
        let lookup_ans = serde_json::json!({
            "accounts": [{"id": 2_000_003_002_u64, "age": 600, "trusted": true, "data": fresh_stats}],
            "clans_of": [{"id": 2_000_003_002_u64, "age": 600, "trusted": true, "data": {"clan_id": null, "tag": null, "role": null, "joined_at": null}}],
            "ladders": [],
            "ticket": null,
            "tasks": []
        })
        .to_string();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            loop {
                let Ok((mut s, _)) = listener.accept().await else { break };
                let ans = lookup_ans.clone();
                tokio::spawn(async move {
                    let mut req = Vec::new();
                    let mut buf = [0u8; 4096];
                    let head_end = loop {
                        let Ok(n @ 1..) = s.read(&mut buf).await else { return };
                        req.extend_from_slice(&buf[..n]);
                        if let Some(p) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                            break p + 4;
                        }
                    };
                    let head = String::from_utf8_lossy(&req[..head_end]).to_ascii_lowercase();
                    let path = head.split_whitespace().nth(1).unwrap_or_default().to_string();
                    let len: usize = head.lines().find_map(|l| l.strip_prefix("content-length:")).map_or(0, |v| v.trim().parse().unwrap());
                    while req.len() < head_end + len {
                        let Ok(n @ 1..) = s.read(&mut buf).await else { return };
                        req.extend_from_slice(&buf[..n]);
                    }
                    if path == "/v1/lookup" {
                        let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{ans}", ans.len());
                        let _ = s.write_all(resp.as_bytes()).await;
                    } else {
                        let _ = s.write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
                    }
                });
            }
        });

        std::fs::write(dir.join(relay::PLACE_FILE), serde_json::json!({"urls": [format!("http://{addr}")], "ca": "", "issued": 1, "public": false}).to_string()).unwrap();
        std::fs::write(dir.join("relay-key.txt"), "1.secret\n").unwrap();
        let relay = Arc::new(Relay::new_plain_for_test(&dir).unwrap());

        let mut clients = fetch::Clients::new().unwrap();
        clients.wg.answer = Some(Arc::new(|url: &str| {
            if url.contains("expected") {
                return (Duration::from_millis(1200), Some(serde_json::json!({"data": {"3248404240": {"average_damage_dealt": 55000.0, "average_frags": 0.9, "win_rate": 51.0}}})));
            }
            (Duration::ZERO, Some(serde_json::json!({"status": "ok", "data": {}})))
        }));
        clients.clans.answer = Some(Arc::new(|_: &str| (Duration::ZERO, Some(serde_json::json!({"clanview": {"clan": {"tag": "LATE"}, "wows_ladder": {"league": 1, "division": 1, "public_rating": 1400}}})))));

        let initial_at = Arc::new(Mutex::new(None::<(u64, u64)>));
        let initial_at_c = initial_at.clone();
        let players_json = dir.join("players.json");
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_r = stop.clone();
        let state = Arc::new(Mutex::new(Served::default()));
        let mut settle = Settle { settler: Settler::new(dir.clone(), dir.join("no-replays"), None), current: String::new(), state: state.clone(), learner: None };
        let log_dir = dir.join("live-log");
        let opts = fetch::Options { karma: true, yuyuko: false, mode: plan_a::Mode::Full };

        let battle_fut = one_battle_with(
            &file,
            arena::read_arena(&file).unwrap(),
            game::Region::Asia,
            RegionSource::Detected,
            &dir,
            opts,
            false,
            None,
            Some(&relay),
            None,
            &[],
            &state,
            &log_dir,
            &mut settle,
            move || stop_r.load(std::sync::atomic::Ordering::Acquire),
            clients,
            move |_clients, _region, plan, _opts, tx, refresh| {
                let players_json = players_json.clone();
                let initial_at_c = initial_at_c.clone();
                async move {
                    if refresh {
                        return;
                    }
                    assert!(plan.need_stats[0] && !plan.need_stats[1], "ColdP cold, FreshP from relay");
                    let ready = fetch::RawPlayer {
                        account_id: Some("2000003001".into()),
                        status: fetch::Status::Ready,
                        karma: Some(5),
                        deep: Some(fetch::DeepStats::default()),
                        ..plan.players[0].clone()
                    };
                    drop(tx.send((0, fetch::Update::Stats(ready), false)));
                    // Wait until first keep() persists both entries to players.json
                    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
                    let t0 = loop {
                        if let Ok(bytes) = std::fs::read(&players_json) {
                            if let Ok(map) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                                if let (Some(c_at), Some(f_at)) = (map["asia:coldp"]["at"].as_u64(), map["asia:freshp"]["at"].as_u64()) {
                                    break (c_at, f_at);
                                }
                            }
                        }
                        assert!(tokio::time::Instant::now() < deadline, "initial players.json never written");
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    };
                    *initial_at_c.lock().unwrap() = Some(t0);
                    // Advance wall-clock by > 1s before late clan arrives
                    tokio::time::sleep(Duration::from_millis(1200)).await;
                    let clan = fetch::PlayerClan { clan_id: Some(777), tag: Some("LATE".into()), ..Default::default() };
                    drop(tx.send((0, fetch::Update::Clan { account_id: "2000003001".into(), clan }, false)));
                }
            },
        );
        let players_json_w = dir.join("players.json");
        let observer = async {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
            loop {
                let clan_saved = std::fs::read(&players_json_w)
                    .ok()
                    .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
                    .is_some_and(|m| m["asia:coldp"]["player"]["clan"]["clan_id"].as_i64() == Some(777));
                if clan_saved {
                    // Let one more tick settle expected table too before stopping.
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    stop.store(true, std::sync::atomic::Ordering::Release);
                    break;
                }
                assert!(tokio::time::Instant::now() < deadline, "late clan never persisted to players.json");
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
        };
        let (res, ()) = tokio::join!(battle_fut, observer);
        res.unwrap();
        srv.abort();

        let (t0_cold, t0_fresh) = initial_at.lock().unwrap().expect("initial timestamps recorded");
        let map: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join("players.json")).unwrap()).unwrap();
        assert_eq!(map["asia:coldp"]["at"].as_u64(), Some(t0_cold), "late clan + table update must not advance ColdP stats age");
        assert_eq!(map["asia:coldp"]["player"]["clan"]["clan_id"].as_i64(), Some(777), "late clan must be persisted");
        assert_eq!(map["asia:coldp"]["full"].as_bool(), Some(true), "full flag must update when late clan lands");
        assert_eq!(map["asia:freshp"]["at"].as_u64(), Some(t0_fresh), "subsequent keep() must not drift shared-fresh age forward");
    }

    #[test]
    fn replay_tail_handles_split_lesta_packets_and_truncation() {
        let dir = std::env::temp_dir().join(format!("potato-radar-tail-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("temp.korablireplay");
        // One complete Lesta roster packet (kind = 0x26 -> renumbered) split across two writes.
        let orig_kind = 0x26u32;
        let payload = [1u8, 2, 3, 4];
        let mut pkt = Vec::new();
        pkt.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        pkt.extend_from_slice(&orig_kind.to_le_bytes());
        pkt.extend_from_slice(&1.0f32.to_bits().to_le_bytes());
        pkt.extend_from_slice(&payload);

        let mut tail = ReplayTail::new();
        std::fs::write(&path, &pkt[..13]).unwrap();
        assert!(tail.refresh(&path, true));
        assert_eq!(tail.lesta_pos, 0, "partial packet must not advance lesta_pos");
        assert_eq!(u32::from_le_bytes(tail.buf[4..8].try_into().unwrap()), orig_kind);

        std::fs::write(&path, &pkt).unwrap();
        assert!(tail.refresh(&path, true));
        assert_eq!(tail.lesta_pos, pkt.len());
        assert_eq!(u32::from_le_bytes(tail.buf[4..8].try_into().unwrap()), live::lesta::renumber(orig_kind));
        assert!(!tail.refresh(&path, true));

        // Truncated replacement resets buffer cleanly.
        std::fs::write(&path, b"ab").unwrap();
        assert!(tail.refresh(&path, true));
        assert_eq!(tail.buf, b"ab");
        assert_eq!(tail.lesta_pos, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn replay_tail_resets_when_replaced_with_larger_file() {
        let dir = std::env::temp_dir().join(format!("potato-radar-tail-m15-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let _clean = CleanDir(dir.clone());
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("temp.wowsreplay");

        let make_pkt = |kind: u32, payload: &[u8]| {
            let mut p = Vec::with_capacity(12 + payload.len());
            p.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            p.extend_from_slice(&kind.to_le_bytes());
            p.extend_from_slice(&1.0f32.to_bits().to_le_bytes());
            p.extend_from_slice(payload);
            p
        };

        // 1. WG replay replaced with a larger file (S2 > S1) having different leading bytes:
        // must reset buf/pos/lesta_pos/ids and re-read from 0 instead of splicing old[0..S1] + new[S1..S2].
        let old_bytes = make_pkt(0x00, &[0x11; 68]); // S1 = 80
        let new_bytes = make_pkt(0x00, &[0x22; 148]); // S2 = 160 > S1
        let mut tail = ReplayTail::new();
        std::fs::write(&path, &old_bytes).unwrap();
        assert!(tail.refresh(&path, false));
        assert_eq!(tail.buf, old_bytes);
        tail.ids.insert("OldPlayer".into(), Roster { human: Some(1001), has_bot: false });

        std::fs::write(&path, &new_bytes).unwrap();
        assert!(tail.refresh(&path, false));
        assert_eq!(tail.buf, new_bytes, "replacement with S2 > S1 must re-read from 0 rather than splice");
        assert_eq!(tail.pos, new_bytes.len() as u64);
        assert_eq!(tail.lesta_pos, 0);
        assert!(tail.ids.is_empty(), "stale roster ids must be cleared on replacement");

        // 2. Identical leading 64 bytes + larger file, but changed `created` timestamp: must still reset.
        if let Some(prev) = tail.created.and_then(|t| t.checked_sub(Duration::from_secs(10))) {
            let mut same_head_new = new_bytes.clone();
            same_head_new[70] = 0x99;
            same_head_new.extend_from_slice(&[0x33; 32]);
            tail.created = Some(prev);
            tail.ids.insert("PrevCreated".into(), Roster { human: Some(1002), has_bot: false });
            std::fs::write(&path, &same_head_new).unwrap();
            assert!(tail.refresh(&path, false));
            assert_eq!(tail.buf, same_head_new, "created timestamp change must reset even when leading 64 bytes match");
            assert!(tail.ids.is_empty());
        }

        // 3. Lesta replay: normal append must NOT false-reset after in-place kind renumbering,
        // while replacement with a larger file (different header) MUST reset and renumber cleanly.
        let lesta_path = dir.join("temp.korablireplay");
        let p1 = make_pkt(0x26, &[0xAA; 16]);
        let p2 = make_pkt(0x26, &[0xBB; 16]);
        let mut combined = p1.clone();
        combined.extend_from_slice(&p2);

        let mut lesta_tail = ReplayTail::new();
        std::fs::write(&lesta_path, &p1).unwrap();
        assert!(lesta_tail.refresh(&lesta_path, true));
        lesta_tail.ids.insert("KeepMe".into(), Roster { human: Some(2001), has_bot: false });

        std::fs::write(&lesta_path, &combined).unwrap();
        assert!(lesta_tail.refresh(&lesta_path, true));
        assert!(lesta_tail.ids.contains_key("KeepMe"), "normal Lesta append must not trigger false prefix mismatch");
        assert_eq!(lesta_tail.lesta_pos, combined.len());
        assert_eq!(u32::from_le_bytes(lesta_tail.buf[4..8].try_into().unwrap()), live::lesta::renumber(0x26));
        assert_eq!(u32::from_le_bytes(lesta_tail.buf[p1.len() + 4..p1.len() + 8].try_into().unwrap()), live::lesta::renumber(0x26));

        let mut lesta_replaced = make_pkt(0x26, &[0xCC; 80]);
        assert!(lesta_replaced.len() > combined.len());
        std::fs::write(&lesta_path, &lesta_replaced).unwrap();
        assert!(lesta_tail.refresh(&lesta_path, true));
        assert!(lesta_tail.ids.is_empty(), "Lesta replacement with S2 > S1 must clear stale ids");
        assert_eq!(lesta_tail.lesta_pos, lesta_replaced.len());
        live::lesta::renumber_all(&mut lesta_replaced);
        assert_eq!(lesta_tail.buf, lesta_replaced, "Lesta replacement must re-read and renumber cleanly without splicing");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn shared_fresh_recomputes_opening_extras_plan() {
        let _guard = UNRECORDED_LOG_LOCK.lock().await;
        let dir = std::env::temp_dir().join(format!("potato-radar-m3-extras-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let _clean = CleanDir(dir.clone());
        std::fs::create_dir_all(&dir).unwrap();

        let file = dir.join("tempArenaInfo.json");
        std::fs::write(
            &file,
            r#"{"clientVersionFromXml":"15,11,0,1","vehicles":[{"id":1,"name":"MissingKarma","relation":0,"shipId":3248404240},{"id":2,"name":"HasKarma","relation":2,"shipId":3248404240}],"matchGroup":"pvp","playersPerTeam":12,"dateTime":"19.12.2026 12:00:00"}"#,
        )
        .unwrap();
        write_test_roster_files(&dir, &[(1, 2_000_004_001, "MissingKarma"), (2, 2_000_004_002, "HasKarma")]);
        std::fs::write(dir.join("expected.json"), r#"{"data":{"3248404240":{"average_damage_dealt":50000.0,"average_frags":0.8,"win_rate":50.0}}}"#).unwrap();

        // Seed HasKarma in local cache WITHOUT karma (so local cache plan initially marks need_extras=true),
        // while MissingKarma is absent from local cache (so local cache plan initially marks need_extras=false when !yuyuko).
        let mut cache = cache::PlayerCache::load(Some(dir.join("players.json")));
        let seed_plan = cache.plan(game::Region::Asia, &["HasKarma".into()], fetch::Options::default(), cache::KEEP_SECS);
        let seed_row = fetch::RawPlayer { account_id: Some("2000004002".into()), status: fetch::Status::Ready, ..fetch::RawPlayer::new("HasKarma") };
        cache.store(game::Region::Asia, &seed_plan, &[seed_row], fetch::Options::default(), true);
        cache.save().unwrap();

        let no_karma_stats = serde_json::json!({
            "account": {"hidden": false, "pvp": {"battles": 300, "wins": 150, "damage": 15_000_000, "frags": 200, "survived": 100}, "solo": {"battles": 300, "wins": 150, "damage": 15_000_000, "frags": 200, "survived": 100}, "karma": null, "base_xp": null, "deep": null},
            "ships": {"3248404240": {"battles": 300, "wins": 150, "damage": 15_000_000, "frags": 200, "survived": 100}}
        });
        let with_karma_stats = serde_json::json!({
            "account": {"hidden": false, "pvp": {"battles": 300, "wins": 150, "damage": 15_000_000, "frags": 200, "survived": 100}, "solo": {"battles": 300, "wins": 150, "damage": 15_000_000, "frags": 200, "survived": 100}, "karma": 12, "base_xp": null, "deep": null},
            "ships": {"3248404240": {"battles": 300, "wins": 150, "damage": 15_000_000, "frags": 200, "survived": 100}}
        });
        let lookup_ans = serde_json::json!({
            "accounts": [
                {"id": 2_000_004_001_u64, "age": 30, "trusted": true, "data": no_karma_stats},
                {"id": 2_000_004_002_u64, "age": 30, "trusted": true, "data": with_karma_stats}
            ],
            "clans_of": [],
            "ladders": [],
            "ticket": null,
            "tasks": []
        })
        .to_string();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            loop {
                let Ok((mut s, _)) = listener.accept().await else { break };
                let ans = lookup_ans.clone();
                tokio::spawn(async move {
                    let mut req = Vec::new();
                    let mut buf = [0u8; 4096];
                    let head_end = loop {
                        let Ok(n @ 1..) = s.read(&mut buf).await else { return };
                        req.extend_from_slice(&buf[..n]);
                        if let Some(p) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                            break p + 4;
                        }
                    };
                    let head = String::from_utf8_lossy(&req[..head_end]).to_ascii_lowercase();
                    let len: usize = head.lines().find_map(|l| l.strip_prefix("content-length:")).map_or(0, |v| v.trim().parse().unwrap());
                    while req.len() < head_end + len {
                        let Ok(n @ 1..) = s.read(&mut buf).await else { return };
                        req.extend_from_slice(&buf[..n]);
                    }
                    let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{ans}", ans.len());
                    let _ = s.write_all(resp.as_bytes()).await;
                });
            }
        });

        std::fs::write(dir.join(relay::PLACE_FILE), serde_json::json!({"urls": [format!("http://{addr}")], "ca": "", "issued": 1, "public": false}).to_string()).unwrap();
        std::fs::write(dir.join("relay-key.txt"), "1.secret\n").unwrap();
        let relay = Arc::new(Relay::new_plain_for_test(&dir).unwrap());

        let captured = Arc::new(Mutex::new(None::<(Vec<bool>, Vec<bool>, Vec<bool>)>));
        let cap_c = captured.clone();
        let clients = fetch::Clients::new().unwrap();
        let state = Arc::new(Mutex::new(Served::default()));
        let mut settle = Settle { settler: Settler::new(dir.clone(), dir.join("no-replays"), None), current: String::new(), state: state.clone(), learner: None };
        let log_dir = dir.join("live-log");
        let opts = fetch::Options { karma: true, yuyuko: false, mode: plan_a::Mode::NoApi };

        one_battle_with(
            &file,
            arena::read_arena(&file).unwrap(),
            game::Region::Asia,
            RegionSource::Detected,
            &dir,
            opts,
            false,
            None,
            Some(&relay),
            None,
            &[],
            &state,
            &log_dir,
            &mut settle,
            || true,
            clients,
            move |_clients, _region, plan, _opts, tx, refresh| {
                let cap_c = cap_c.clone();
                async move {
                    if !refresh {
                        let pending_extras = plan.players.iter().map(|p| p.waits("extras")).collect();
                        *cap_c.lock().unwrap() = Some((plan.need_stats.clone(), plan.need_extras.clone(), pending_extras));
                        for (i, need) in plan.need_extras.iter().enumerate() {
                            if *need {
                                drop(tx.send((i, fetch::Update::Extras(Some(9), None), false)));
                            }
                        }
                    }
                }
            },
        )
        .await
        .unwrap();
        srv.abort();

        let (need_stats, need_extras, pending_extras) = captured.lock().unwrap().clone().expect("opening plan captured");
        assert_eq!(need_stats, vec![false, false], "both rows supplied by shared.fresh");
        assert_eq!(need_extras, vec![true, false], "MissingKarma needs karma fetch; HasKarma already got karma from relay");
        assert_eq!(pending_extras, vec![true, false], "pending extras markers must match recomputed plan");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn competing_refresh_and_table_events_do_not_fragment_clan_upload_batch() {
        let _guard = UNRECORDED_LOG_LOCK.lock().await;
        let dir = std::env::temp_dir().join(format!("potato-radar-m5-interleave-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let _clean = CleanDir(dir.clone());
        std::fs::create_dir_all(&dir).unwrap();

        let vehicles: Vec<String> = (1..=4).map(|i| format!(r#"{{"id":{i},"name":"P{i}","relation":{},"shipId":3248404240}}"#, if i == 1 { 0 } else { 2 })).collect();
        let file = dir.join("tempArenaInfo.json");
        std::fs::write(&file, format!(r#"{{"vehicles":[{}],"matchGroup":"pvp","playersPerTeam":12,"dateTime":"19.12.2026 12:00:00"}}"#, vehicles.join(","))).unwrap();
        let expected_path = dir.join("expected.json");
        std::fs::write(&expected_path, r#"{"data":{"3248404240":{"average_damage_dealt":50000.0,"average_frags":0.8,"win_rate":50.0}}}"#).unwrap();
        std::fs::File::options().write(true).open(&expected_path).unwrap().set_modified(SystemTime::now() - Duration::from_secs(2 * 86_400)).unwrap();

        // Seed P1 in local cache so background refresh runs and relay lookup gets a ticket.
        let mut cache = cache::PlayerCache::load(Some(dir.join("players.json")));
        let fought = fetch::Combat { battles: 100, wins: 50, damage: 5_000_000, frags: 80, ..Default::default() };
        let seed_plan = cache.plan(game::Region::Asia, &["P1".into()], fetch::Options::default(), cache::KEEP_SECS);
        let p1_seed = fetch::RawPlayer {
            account_id: Some("1000".into()),
            status: fetch::Status::Ready,
            overall: fought,
            ships: HashMap::from([("3248404240".into(), fought)]),
            ..fetch::RawPlayer::new("P1")
        };
        cache.store(game::Region::Asia, &seed_plan, &[p1_seed], fetch::Options::default(), true);
        cache.save().unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let uploads = Arc::new(Mutex::new(Vec::<(usize, usize)>::new()));
        let up_c = uploads.clone();
        let srv = tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            loop {
                let Ok((mut s, _)) = listener.accept().await else { break };
                let up_c = up_c.clone();
                tokio::spawn(async move {
                    let mut req = Vec::new();
                    let mut buf = [0u8; 4096];
                    let head_end = loop {
                        let Ok(n @ 1..) = s.read(&mut buf).await else { return };
                        req.extend_from_slice(&buf[..n]);
                        if let Some(p) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                            break p + 4;
                        }
                    };
                    let head = String::from_utf8_lossy(&req[..head_end]).to_ascii_lowercase();
                    let path = head.split_whitespace().nth(1).unwrap_or_default().to_string();
                    let len: usize = head.lines().find_map(|l| l.strip_prefix("content-length:")).map_or(0, |v| v.trim().parse().unwrap());
                    while req.len() < head_end + len {
                        let Ok(n @ 1..) = s.read(&mut buf).await else { return };
                        req.extend_from_slice(&buf[..n]);
                    }
                    if path == "/v1/lookup" {
                        let ans = r#"{"accounts":[],"clans_of":[],"ladders":[],"ticket":"t-interleave","tasks":[]}"#;
                        let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{ans}", ans.len());
                        let _ = s.write_all(resp.as_bytes()).await;
                    } else if path == "/v1/upload" {
                        let plain = relay::gunzip_for_test(&req[head_end..head_end + len]).unwrap();
                        let v: serde_json::Value = serde_json::from_slice(&plain).unwrap();
                        let n_stats = v["accounts"].as_array().map_or(0, Vec::len);
                        let n_clans = v["clans_of"].as_array().map_or(0, Vec::len);
                        up_c.lock().unwrap().push((n_stats, n_clans));
                        let _ = s.write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
                    } else {
                        let _ = s.write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
                    }
                });
            }
        });

        std::fs::write(dir.join(relay::PLACE_FILE), serde_json::json!({"urls": [format!("http://{addr}")], "ca": "", "issued": 1, "public": false}).to_string()).unwrap();
        std::fs::write(dir.join("relay-key.txt"), "1.secret\n").unwrap();
        let relay = Arc::new(Relay::new_plain_for_test(&dir).unwrap());

        let mut http = radar_core::api::Http::new(radar_core::api::ApiConfig { spacing: Duration::ZERO, retry_attempts: 0, ..Default::default() }).unwrap();
        http.answer = Some(Arc::new(|url: &str| {
            if url.contains("expected") {
                return (Duration::from_millis(350), Some(serde_json::json!({"data": {"3248404240": {"average_damage_dealt": 55000.0, "average_frags": 0.9, "win_rate": 51.0}}})));
            }
            if url.contains("claninfo/") {
                return (Duration::ZERO, Some(serde_json::json!({"clanview": {"clan": {"tag": "TAG"}, "wows_ladder": {"league": 1, "division": 1, "public_rating": 1500}}})));
            }
            (Duration::ZERO, Some(serde_json::json!({"status": "ok", "data": {}})))
        }));
        let mut clients = fetch::Clients::new().unwrap();
        clients.vortex = http.clone();
        clients.wg = http.clone();
        clients.yuyuko = http.clone();
        clients.clans = http;

        let release_refresh = Arc::new(tokio::sync::Notify::new());
        let refresh_done = Arc::new(tokio::sync::Notify::new());
        let state = Arc::new(Mutex::new(Served::default()));
        let mut settle = Settle { settler: Settler::new(dir.clone(), dir.join("no-replays"), None), current: String::new(), state: state.clone(), learner: None };
        let log_dir = dir.join("live-log");
        let full = fetch::Options { karma: false, yuyuko: false, mode: plan_a::Mode::Full };

        one_battle_with(
            &file,
            arena::read_arena(&file).unwrap(),
            game::Region::Asia,
            RegionSource::Detected,
            &dir,
            full,
            false,
            None,
            Some(&relay),
            None,
            &[],
            &state,
            &log_dir,
            &mut settle,
            || false,
            clients,
            move |clients, _region, plan, _opts, tx, refresh| {
                let release_refresh = release_refresh.clone();
                let refresh_done = refresh_done.clone();
                async move {
                    if refresh {
                        // Wait until first clan has already arrived in sink before completing refresh.
                        release_refresh.notified().await;
                        for (i, p) in plan.players.iter().enumerate().filter(|(i, _)| plan.need_stats[*i]) {
                            let ready = fetch::RawPlayer {
                                account_id: Some((1000 + i).to_string()),
                                status: fetch::Status::Ready,
                                deep: Some(fetch::DeepStats::default()),
                                clan: Some(fetch::PlayerClan::default()),
                                ..p.clone()
                            };
                            drop(tx.send((i, fetch::Update::Stats(ready), true)));
                        }
                        refresh_done.notify_one();
                        return;
                    }
                    // Cold players P2..P4 stats arrive immediately.
                    for (i, p) in plan.players.iter().enumerate().filter(|(i, _)| plan.need_stats[*i]) {
                        let ready = fetch::RawPlayer {
                            account_id: Some((1000 + i).to_string()),
                            status: fetch::Status::Ready,
                            deep: Some(fetch::DeepStats::default()),
                            ..p.clone()
                        };
                        drop(tx.send((i, fetch::Update::Stats(ready), false)));
                    }
                    // Deliver first clan (P2) into sink, then release competing refresh + table events!
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    let c1 = fetch::PlayerClan { clan_id: Some(701), tag: Some("C1".into()), ..Default::default() };
                    if let Some(sink) = &clients.sink {
                        sink.lock().unwrap().clans.push((1001, c1.clone()));
                    }
                    drop(tx.send((1, fetch::Update::Clan { account_id: "1001".into(), clan: c1 }, false)));
                    release_refresh.notify_one();
                    refresh_done.notified().await;
                    // Give the live loop a full tick to process `refreshed` and `tables_changed` while this task stays alive.
                    tokio::time::sleep(Duration::from_millis(650)).await;
                    // Deliver remaining clans (P3, P4) and settle.
                    for i in 2..=3 {
                        let c = fetch::PlayerClan { clan_id: Some(700 + i as i64), tag: Some(format!("C{i}")), ..Default::default() };
                        if let Some(sink) = &clients.sink {
                            sink.lock().unwrap().clans.push((1000 + i as u64, c.clone()));
                        }
                        drop(tx.send((i, fetch::Update::Clan { account_id: (1000 + i).to_string(), clan: c }, false)));
                    }
                }
            },
        )
        .await
        .unwrap();

        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while uploads.lock().unwrap().iter().all(|(_, nc)| *nc == 0) && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        srv.abort();
        let clan_batches: Vec<usize> = uploads.lock().unwrap().iter().filter_map(|(_, nc)| (*nc > 0).then_some(*nc)).collect();
        assert_eq!(clan_batches, vec![3], "competing refresh/table flushes must not split clan batch, got {clan_batches:?}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn full_inputs_recoveries_persist_to_player_cache_without_advancing_age() {
        let _guard = UNRECORDED_LOG_LOCK.lock().await;
        let dir = std::env::temp_dir().join(format!("potato-radar-r2-full-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let _clean = CleanDir(dir.clone());
        std::fs::create_dir_all(&dir).unwrap();

        let file = dir.join("tempArenaInfo.json");
        std::fs::write(
            &file,
            r#"{"vehicles":[{"id":1,"name":"RecoverP","relation":0,"shipId":3248404240}],"matchGroup":"pvp","playersPerTeam":12,"dateTime":"19.12.2026 12:00:00"}"#,
        )
        .unwrap();
        std::fs::write(dir.join("expected.json"), r#"{"data":{"3248404240":{"average_damage_dealt":50000.0,"average_frags":0.8,"win_rate":50.0}}}"#).unwrap();

        let initial_at = Arc::new(Mutex::new(None::<u64>));
        let initial_at_c = initial_at.clone();
        let players_json = dir.join("players.json");

        let mut http = radar_core::api::Http::new(radar_core::api::ApiConfig { spacing: Duration::ZERO, retry_attempts: 0, ..Default::default() }).unwrap();
        http.answer = Some(Arc::new(move |url: &str| {
            if url.contains("/clans/") {
                // Record the initial persisted stats `at` before full_inputs recovers the missing clan.
                if let Ok(bytes) = std::fs::read(&players_json) {
                    if let Ok(map) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                        assert_eq!(map["asia:recoverp"]["full"].as_bool(), Some(false), "initial entry should lack clan");
                        *initial_at_c.lock().unwrap() = map["asia:recoverp"]["at"].as_u64();
                    }
                }
                return (
                    Duration::from_millis(1200),
                    Some(serde_json::json!({"status": "ok", "data": {"clan_id": 888, "role": "private", "joined_at": 1700000000, "clan": {"tag": "REC"}}})),
                );
            }
            if url.contains("claninfo/") {
                return (
                    Duration::ZERO,
                    Some(serde_json::json!({"clanview": {"clan": {"tag": "REC"}, "wows_ladder": {"league": 1, "division": 1, "public_rating": 1500}}})),
                );
            }
            (Duration::ZERO, Some(serde_json::json!({"status": "ok", "data": {}})))
        }));
        let mut clients = fetch::Clients::new().unwrap();
        clients.vortex = http.clone();
        clients.wg = http.clone();
        clients.yuyuko = http.clone();
        clients.clans = http;

        let state = Arc::new(Mutex::new(Served::default()));
        let mut settle = Settle { settler: Settler::new(dir.clone(), dir.join("no-replays"), None), current: String::new(), state: state.clone(), learner: None };
        let log_dir = dir.join("live-log");
        let full = fetch::Options { karma: false, yuyuko: false, mode: plan_a::Mode::Full };

        one_battle_with(
            &file,
            arena::read_arena(&file).unwrap(),
            game::Region::Asia,
            RegionSource::Detected,
            &dir,
            full,
            false,
            None,
            None,
            None,
            &[],
            &state,
            &log_dir,
            &mut settle,
            || false,
            clients,
            |_clients, _region, plan, _opts, tx, refresh| async move {
                if !refresh {
                    // Stats + deep succeed, but opening clan fails/trips -> delegated to full_inputs.
                    let ready = fetch::RawPlayer {
                        account_id: Some("2000005001".into()),
                        status: fetch::Status::Ready,
                        deep: Some(fetch::DeepStats { has_pvp: true, pvp_battles: 100, ..Default::default() }),
                        clan: None,
                        ..plan.players[0].clone()
                    };
                    drop(tx.send((0, fetch::Update::Stats(ready), false)));
                }
            },
        )
        .await
        .unwrap();

        let t0 = initial_at.lock().unwrap().expect("initial players.json at recorded before full_inputs recovery");
        let map: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join("players.json")).unwrap()).unwrap();
        assert_eq!(map["asia:recoverp"]["player"]["clan"]["clan_id"].as_i64(), Some(888), "recovered clan must persist to players.json");
        assert_eq!(map["asia:recoverp"]["full"].as_bool(), Some(true), "Entry::full must flip to true after full_inputs recovery");
        assert_eq!(map["asia:recoverp"]["at"].as_u64(), Some(t0), "full_inputs metadata recovery must preserve original stats age");
    }

    #[tokio::test]
    async fn ru_proactive_assist_fills_immediately_without_local_vortex_fetch() {
        let _guard = UNRECORDED_LOG_LOCK.lock().await;
        let dir = std::env::temp_dir().join(format!("potato-radar-ru-assist-full-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let file = dir.join("tempArenaInfo.json");
        std::fs::write(
            &file,
            r#"{"vehicles":[{"id":1,"name":"RuAlpha","relation":0,"shipId":3248404240},{"id":2,"name":"RuBeta","relation":2,"shipId":3248404240}],"matchGroup":"pvp","clientVersionFromXml":"25,11,0,1"}"#,
        )
        .unwrap();
        std::fs::write(dir.join("expected.json"), r#"{"data":{"3248404240":{"average_damage_dealt":50000.0,"average_frags":0.8,"win_rate":50.0}}}"#).unwrap();

        struct RuAllUrgent {
            reasons: Arc<Mutex<Vec<String>>>,
        }
        impl UrgentSender for RuAllUrgent {
            fn can_send(&self) -> bool { true }
            fn send_urgent(&self, _region: game::Region, players: Vec<relay::UrgentPlayer>) -> std::pin::Pin<Box<dyn std::future::Future<Output = relay::UrgentOutcome> + Send + '_>> {
                *self.reasons.lock().unwrap() = players.iter().map(|p| p.reason.clone()).collect();
                Box::pin(async move {
                    let rec = serde_json::json!({
                        "account": {"hidden": false, "pvp": {"battles": 120, "wins": 65, "damage": 6_000_000, "frags": 120, "survived": 50}, "solo": {"battles": 120, "wins": 65, "damage": 6_000_000, "frags": 120, "survived": 50}},
                        "ships": {"3248404240": {"battles": 120, "wins": 65, "damage": 6_000_000, "frags": 120, "survived": 50}}
                    });
                    let ans: relay::UrgentAnswer = serde_json::from_value(serde_json::json!({
                        "accounts": [
                            {"id": 7001, "age": 10, "trusted": true, "data": rec},
                            {"id": 7002, "age": 10, "trusted": true, "data": rec}
                        ],
                        "names": {"rualpha": 7001, "rubeta": 7002},
                        "unsupported": false
                    }))
                    .unwrap();
                    relay::UrgentOutcome::Answer(ans)
                })
            }
        }

        let reasons = Arc::new(Mutex::new(Vec::new()));
        let urgent: Arc<dyn UrgentSender> = Arc::new(RuAllUrgent { reasons: reasons.clone() });
        let fetch_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let fetch_calls_c = fetch_calls.clone();
        let clients = fetch::Clients::new().unwrap();
        let state = Arc::new(Mutex::new(Served::default()));
        let mut settle = Settle { settler: Settler::new(dir.clone(), dir.join("no-replays"), None), current: String::new(), state: state.clone(), learner: None };
        let log_dir = dir.join("live-log");

        one_battle_with(
            &file,
            arena::read_arena(&file).unwrap(),
            game::Region::Ru,
            RegionSource::Detected,
            &dir,
            fetch::Options::default(),
            false,
            None,
            None,
            Some(urgent),
            &[],
            &state,
            &log_dir,
            &mut settle,
            || false,
            clients,
            move |_clients, _region, _plan, _opts, _tx, refresh| {
                let fetch_calls_c = fetch_calls_c.clone();
                async move {
                    if !refresh {
                        fetch_calls_c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    }
                }
            },
        )
        .await
        .unwrap();

        assert_eq!(fetch_calls.load(std::sync::atomic::Ordering::SeqCst), 0, "RU proactive assist filling all rows must not invoke local fetch_fn");
        assert_eq!(*reasons.lock().unwrap(), vec!["ru_assist".to_string(), "ru_assist".to_string()]);
        let map: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join("players.json")).unwrap()).unwrap();
        assert_eq!(map["ru:rualpha"]["player"]["status"], "ready");
        assert_eq!(map["ru:rubeta"]["player"]["status"], "ready");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn ru_proactive_assist_falls_back_locally_only_for_unfilled_rows() {
        let _guard = UNRECORDED_LOG_LOCK.lock().await;
        let dir = std::env::temp_dir().join(format!("potato-radar-ru-assist-partial-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let file = dir.join("tempArenaInfo.json");
        std::fs::write(
            &file,
            r#"{"vehicles":[{"id":1,"name":"RuFilled","relation":0,"shipId":3248404240},{"id":2,"name":"RuMissing","relation":2,"shipId":3248404240}],"matchGroup":"pvp","clientVersionFromXml":"25,11,0,1"}"#,
        )
        .unwrap();
        std::fs::write(dir.join("expected.json"), r#"{"data":{"3248404240":{"average_damage_dealt":50000.0,"average_frags":0.8,"win_rate":50.0}}}"#).unwrap();

        struct RuPartialUrgent;
        impl UrgentSender for RuPartialUrgent {
            fn can_send(&self) -> bool { true }
            fn send_urgent(&self, _region: game::Region, _players: Vec<relay::UrgentPlayer>) -> std::pin::Pin<Box<dyn std::future::Future<Output = relay::UrgentOutcome> + Send + '_>> {
                Box::pin(async move {
                    let rec = serde_json::json!({
                        "account": {"hidden": false, "pvp": {"battles": 80, "wins": 40, "damage": 4_000_000, "frags": 80, "survived": 30}, "solo": {"battles": 80, "wins": 40, "damage": 4_000_000, "frags": 80, "survived": 30}},
                        "ships": {"3248404240": {"battles": 80, "wins": 40, "damage": 4_000_000, "frags": 80, "survived": 30}}
                    });
                    let ans: relay::UrgentAnswer = serde_json::from_value(serde_json::json!({
                        "accounts": [{"id": 8001, "age": 10, "trusted": true, "data": rec}],
                        "names": {"rufilled": 8001},
                        "unsupported": false
                    }))
                    .unwrap();
                    relay::UrgentOutcome::Answer(ans)
                })
            }
        }

        let urgent: Arc<dyn UrgentSender> = Arc::new(RuPartialUrgent);
        let fallback_need_stats = Arc::new(Mutex::new(Vec::<Vec<bool>>::new()));
        let fallback_need_stats_c = fallback_need_stats.clone();
        let clients = fetch::Clients::new().unwrap();
        let state = Arc::new(Mutex::new(Served::default()));
        let mut settle = Settle { settler: Settler::new(dir.clone(), dir.join("no-replays"), None), current: String::new(), state: state.clone(), learner: None };
        let log_dir = dir.join("live-log");

        one_battle_with(
            &file,
            arena::read_arena(&file).unwrap(),
            game::Region::Ru,
            RegionSource::Detected,
            &dir,
            fetch::Options::default(),
            false,
            None,
            None,
            Some(urgent),
            &[],
            &state,
            &log_dir,
            &mut settle,
            || false,
            clients,
            move |_clients, _region, plan, _opts, tx, refresh| {
                let fallback_need_stats_c = fallback_need_stats_c.clone();
                async move {
                    if !refresh {
                        fallback_need_stats_c.lock().unwrap().push(plan.need_stats.clone());
                        if plan.need_stats[1] {
                            let ready = fetch::RawPlayer { account_id: Some("8002".into()), status: fetch::Status::Ready, ..fetch::RawPlayer::new("RuMissing") };
                            drop(tx.send((1, fetch::Update::Stats(ready), false)));
                        }
                    }
                }
            },
        )
        .await
        .unwrap();

        assert_eq!(*fallback_need_stats.lock().unwrap(), vec![vec![false, true]], "fallback fetch must request stats ONLY for the unfilled row");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn ru_proactive_assist_full_mode_marks_extras_pending_until_extras_land() {
        let _guard = UNRECORDED_LOG_LOCK.lock().await;
        let dir = std::env::temp_dir().join(format!("potato-radar-ru-assist-full-mode-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let file = dir.join("tempArenaInfo.json");
        std::fs::write(
            &file,
            r#"{"vehicles":[{"id":1,"name":"RuFull","relation":0,"shipId":3248404240}],"matchGroup":"pvp","clientVersionFromXml":"25,11,0,1"}"#,
        )
        .unwrap();
        std::fs::write(dir.join("expected.json"), r#"{"data":{"3248404240":{"average_damage_dealt":50000.0,"average_frags":0.8,"win_rate":50.0}}}"#).unwrap();

        struct RuFullUrgent;
        impl UrgentSender for RuFullUrgent {
            fn can_send(&self) -> bool { true }
            fn send_urgent(&self, _region: game::Region, _players: Vec<relay::UrgentPlayer>) -> std::pin::Pin<Box<dyn std::future::Future<Output = relay::UrgentOutcome> + Send + '_>> {
                Box::pin(async move {
                    let deep = serde_json::to_value(fetch::DeepStats { has_pvp: true, pvp_battles: 120, ..Default::default() }).unwrap();
                    let rec = serde_json::json!({
                        "account": {"hidden": false, "pvp": {"battles": 120, "wins": 65, "damage": 6_000_000, "frags": 120, "survived": 50}, "solo": {"battles": 120, "wins": 65, "damage": 6_000_000, "frags": 120, "survived": 50}, "deep": deep},
                        "ships": {"3248404240": {"battles": 120, "wins": 65, "damage": 6_000_000, "frags": 120, "survived": 50}}
                    });
                    let ans: relay::UrgentAnswer = serde_json::from_value(serde_json::json!({
                        "accounts": [{"id": 9001, "age": 10, "trusted": true, "data": rec}],
                        "names": {"rufull": 9001},
                        "unsupported": false
                    }))
                    .unwrap();
                    relay::UrgentOutcome::Answer(ans)
                })
            }
        }

        let urgent: Arc<dyn UrgentSender> = Arc::new(RuFullUrgent);
        let mut http = radar_core::api::Http::new(radar_core::api::ApiConfig { spacing: Duration::ZERO, retry_attempts: 0, ..Default::default() }).unwrap();
        http.answer = Some(Arc::new(|url: &str| {
            if url.contains("/clans/") {
                return (
                    Duration::ZERO,
                    Some(serde_json::json!({"status": "ok", "data": {"clan_id": 555, "role": "private", "joined_at": 1700000000, "clan": {"tag": "RUC"}}})),
                );
            }
            if url.contains("claninfo/") {
                return (
                    Duration::ZERO,
                    Some(serde_json::json!({"clanview": {"clan": {"tag": "RUC"}, "wows_ladder": {"league": 1, "division": 1, "public_rating": 1500}}})),
                );
            }
            (Duration::ZERO, Some(serde_json::json!({"status": "ok", "data": {}})))
        }));
        let mut clients = fetch::Clients::new().unwrap();
        clients.vortex = http.clone();
        clients.wg = http.clone();
        clients.yuyuko = http.clone();
        clients.clans = http;
        let state = Arc::new(Mutex::new(Served::default()));
        let state_c = state.clone();
        let mut settle = Settle { settler: Settler::new(dir.clone(), dir.join("no-replays"), None), current: String::new(), state: state.clone(), learner: None };
        let log_dir = dir.join("live-log");
        let full = fetch::Options { karma: false, yuyuko: false, mode: plan_a::Mode::Full };
        let players_json = dir.join("players.json");

        one_battle_with(
            &file,
            arena::read_arena(&file).unwrap(),
            game::Region::Ru,
            RegionSource::Detected,
            &dir,
            full,
            false,
            None,
            None,
            Some(urgent),
            &[],
            &state,
            &log_dir,
            &mut settle,
            || false,
            clients,
            move |_clients, _region, plan, _opts, tx, refresh| {
                let state_c = state_c.clone();
                async move {
                    if !refresh {
                        assert_eq!(plan.need_stats, vec![false]);
                        assert_eq!(plan.need_extras, vec![true]);
                        tokio::time::sleep(Duration::from_millis(120)).await;
                        let battle_json: serde_json::Value = serde_json::from_str(
                            state_c.lock().unwrap().battle.as_deref().expect("battle view must be published"),
                        )
                        .unwrap();
                        let pending = battle_json["allies"]["players"][0]["pending"].as_array().unwrap();
                        assert!(pending.iter().any(|v| v == "extras"), "pending must include extras until Update::ExtrasFull lands: {pending:?}");
                        let clan = fetch::PlayerClan { clan_id: Some(555), tag: Some("RUC".into()), ..Default::default() };
                        drop(tx.send((0, fetch::Update::ExtrasFull { karma: None, recent: None, deep: None, deep_refresh: None, clan: Some(clan) }, false)));
                    }
                }
            },
        )
        .await
        .unwrap();

        let map: serde_json::Value = serde_json::from_slice(&std::fs::read(&players_json).unwrap()).unwrap();
        assert_eq!(map["ru:rufull"]["player"]["clan"]["clan_id"].as_i64(), Some(555));
        assert_eq!(map["ru:rufull"]["full"].as_bool(), Some(true));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn roster_stream_with_packets(packets: &[&[(i64, &str, i64, i64, i64)]], base_after: bool) -> Vec<u8> {
        let mut out = Vec::new();
        if !base_after {
            push_packet(&mut out, 0x0, &[1, 0, 0, 0, 1, 0, 0, 0, 0, 0]);
        }
        let mut create = Vec::new();
        create.extend_from_slice(&1i32.to_le_bytes());
        create.extend_from_slice(&1i16.to_le_bytes());
        create.extend_from_slice(&[0u8; 32]);
        create.extend_from_slice(&1u32.to_le_bytes());
        create.push(0u8);
        push_packet(&mut out, 0x5, &create);

        let empty = roster_pickle(&[]);
        for rows in packets {
            let mut pkl = vec![b'('];
            for &(id, name, acc, team, ship) in *rows {
                pkl.push(b'(');
                for (k, v) in [(0, id), (2, acc), (3, team), (4, id), (5, ship)] {
                    pkl.extend_from_slice(format!("I{k}\nI{v}\n").as_bytes());
                    pkl.push(0x86);
                }
                pkl.extend_from_slice(b"I1\nU");
                pkl.push(name.len() as u8);
                pkl.extend_from_slice(name.as_bytes());
                pkl.push(0x86);
                pkl.push(b'l');
            }
            pkl.extend_from_slice(b"l.");

            let mut args = Vec::new();
            push_blob(&mut args, &pkl);
            push_blob(&mut args, &empty);
            push_blob(&mut args, &empty);

            let mut call = Vec::new();
            call.extend_from_slice(&1u32.to_le_bytes());
            call.extend_from_slice(&0u32.to_le_bytes());
            call.extend_from_slice(&(args.len() as u32).to_le_bytes());
            call.extend_from_slice(&args);
            push_packet(&mut out, 0x8, &call);
        }
        if base_after {
            push_packet(&mut out, 0x0, &[1, 0, 0, 0, 1, 0, 0, 0, 0, 0]);
        }
        out
    }

    #[tokio::test]
    async fn streamer_mode_roster_works_across_cn_wg_cw_vote_and_recovery() {
        let root = std::env::temp_dir().join(format!("potato-radar-h5-streamer-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let _clean = CleanDir(root.clone());
        for path in ["model/export/defs", "replays"] {
            std::fs::create_dir_all(root.join(path)).unwrap();
        }
        std::fs::write(root.join("model/export/defs/15_11_0.json"), minimal_roster_defs("15_11_0")).unwrap();
        let file = root.join("replays/tempArenaInfo.json");
        let temp = root.join("replays/temp.wowsreplay");

        // 1. CN battle under StreamerMode: RosterWait::Complete, checked_cn_file, recover, late_vote
        let cn_json = br#"{"playerName":"me","vehicles":[
            {"id":1,"name":"me","relation":0,"shipId":101},
            {"id":2,"name":"Player_001","relation":1,"shipId":102},
            {"id":3,"name":"Player_002","relation":2,"shipId":103}
        ],"matchGroup":"pvp","playersPerTeam":12,"clientVersionFromXml":"15,11,0,1"}"#;
        std::fs::write(&file, cn_json).unwrap();
        let cn_arena = arena::parse_arena_bytes(cn_json).unwrap();
        let cn_rows = [
            (1, "me", 7_000_000_001, 0, 101),
            (2, "RealCnAlly", 7_000_000_002, 0, 102),
            (3, "RealCnFoe", 7_000_000_003, 1, 103),
        ];
        std::fs::write(&temp, roster_stream_with_packets(&[&cn_rows], false)).unwrap();

        let cn_ids = tokio::time::timeout(Duration::from_secs(2), roster_ids_wait(&cn_arena, &root, &file, RosterWait::Complete)).await.unwrap();
        assert_eq!(cn_ids["me"].human, Some(7_000_000_001));
        assert_eq!(cn_ids["Player_001"].human, Some(7_000_000_002));
        assert_eq!(cn_ids["Player_002"].human, Some(7_000_000_003));
        assert_eq!(checked_cn_file(&cn_arena, &root, &file).unwrap().ids["Player_001"].human, Some(7_000_000_002));
        assert_eq!(late_vote(&cn_arena, &root, &file, game::Region::Asia), Some(game::Region::Cn));

        let unavail: Vec<_> = cn_arena.vehicles.iter().map(|v| fetch::RawPlayer::new(&v.name)).collect();
        let recovered = CnRosterRetry::default().recover(&cn_arena, &root, &file, None, &unavail, fetch::Options::default(), false).unwrap();
        assert_eq!(recovered.players[1].account_id.as_deref(), Some("7000000002"));
        assert_eq!(recovered.players[2].account_id.as_deref(), Some("7000000003"));

        // 2. WG CW battle under StreamerMode: RosterWait::Complete, checked_wg_clan_file, recover_wg_clan, late_vote
        let cw_json = br#"{"playerName":"me","vehicles":[
            {"id":1,"name":"me","relation":0,"shipId":101},
            {"id":2,"name":"Player_001","relation":1,"shipId":102},
            {"id":3,"name":"Player_002","relation":2,"shipId":103}
        ],"matchGroup":"clan","playersPerTeam":7,"clientVersionFromXml":"15,11,0,1"}"#;
        std::fs::write(&file, cw_json).unwrap();
        let cw_arena = arena::parse_arena_bytes(cw_json).unwrap();
        let cw_rows = [
            (1, "me", 2_000_000_001, 0, 101),
            (2, "RealAsiaAlly", 2_000_000_002, 0, 102),
            (3, "RealEuEnemy", 500_000_003, 1, 103),
        ];
        std::fs::write(&temp, roster_stream_with_packets(&[&cw_rows], false)).unwrap();

        let cw_ids = tokio::time::timeout(Duration::from_secs(2), roster_ids_wait(&cw_arena, &root, &file, RosterWait::Complete)).await.unwrap();
        assert_eq!(cw_ids["Player_001"].human, Some(2_000_000_002));
        assert_eq!(cw_ids["Player_002"].human, Some(500_000_003));
        assert_eq!(checked_wg_clan_file(&cw_arena, &root, &file).unwrap().ids["Player_002"].human, Some(500_000_003));
        assert_eq!(late_vote(&cw_arena, &root, &file, game::Region::Eu), Some(game::Region::Asia));

        let cw_unavail: Vec<_> = cw_arena.vehicles.iter().map(|v| fetch::RawPlayer::new(&v.name)).collect();
        let cw_recovered = CnRosterRetry::default().recover_wg_clan(&cw_arena, &root, &file, &cw_unavail, fetch::Options::default(), false).unwrap();
        assert_eq!(cw_recovered.players[1].account_id.as_deref(), Some("2000000002"));
        assert_eq!(cw_recovered.players[2].account_id.as_deref(), Some("500000003"));

        // 3. WG non-CW RosterWait::Vote and late_vote under StreamerMode
        std::fs::write(&file, cn_json).unwrap();
        let wg_rows = [
            (1, "me", 2_000_000_001, 0, 101),
            (2, "RealAsiaAlly", 2_000_000_002, 0, 102),
            (3, "RealAsiaFoe", 2_000_000_003, 1, 103),
        ];
        std::fs::write(&temp, roster_stream_with_packets(&[&wg_rows], false)).unwrap();
        let vote_ids = tokio::time::timeout(Duration::from_secs(2), roster_ids_wait(&cn_arena, &root, &file, RosterWait::Vote)).await.unwrap();
        assert_eq!(vote_ids["me"].human, Some(2_000_000_001));
        assert_eq!(vote_ids["Player_001"].human, Some(2_000_000_002));
        assert_eq!(vote_ids["Player_002"].human, Some(2_000_000_003));
        assert_eq!(late_vote(&cn_arena, &root, &file, game::Region::Eu), Some(game::Region::Asia));
    }

    #[tokio::test]
    async fn cn_roster_waits_past_early_partial_packet_and_late_base_player_create() {
        let root = std::env::temp_dir().join(format!("potato-radar-h7-cn-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let _clean = CleanDir(root.clone());
        for path in ["model/export/defs", "replays"] {
            std::fs::create_dir_all(root.join(path)).unwrap();
        }
        std::fs::write(root.join("model/export/defs/15_11_0.json"), minimal_roster_defs("15_11_0")).unwrap();
        let file = root.join("replays/tempArenaInfo.json");
        let temp = root.join("replays/temp.wowsreplay");

        let vehicles: Vec<String> = (1..=24)
            .map(|i| {
                let rel = if i == 1 { 0 } else if i <= 12 { 1 } else { 2 };
                let name = if i == 1 { "me".to_string() } else { format!("Player_{:03}", i - 1) };
                format!(r#"{{"id":{i},"name":"{name}","relation":{rel},"shipId":{}}}"#, 200 + i)
            })
            .collect();
        let arena_json = format!(r#"{{"playerName":"me","vehicles":[{}],"matchGroup":"pvp","playersPerTeam":12,"clientVersionFromXml":"15,11,0,1"}}"#, vehicles.join(","));
        std::fs::write(&file, &arena_json).unwrap();
        let arena = arena::parse_arena_bytes(arena_json.as_bytes()).unwrap();
        let real_names: Vec<String> = (1..=24).map(|i| if i == 1 { "me".into() } else { format!("RealCn{i}") }).collect();
        let full: Vec<(i64, &str, i64, i64, i64)> = (1..=24)
            .map(|i| (i as i64, real_names[i - 1].as_str(), 7_000_000_000 + i as i64, i64::from(i > 12), 200 + i as i64))
            .collect();

        // Early 2-player CN packet before full 24-player packet
        std::fs::write(&temp, roster_stream_with_packets(&[&full[..2], &full], false)).unwrap();
        let ids = tokio::time::timeout(Duration::from_secs(2), roster_ids_wait(&arena, &root, &file, RosterWait::Complete)).await.unwrap();
        assert_eq!(ids.len(), 24);
        assert_eq!(ids["Player_023"].human, Some(7_000_000_024));

        // Full 24-player packet arriving before 0x0 BasePlayerCreate
        std::fs::write(&temp, roster_stream_with_packets(&[&full], true)).unwrap();
        let ids_late = checked_cn_file(&arena, &root, &file).unwrap().ids;
        assert_eq!(ids_late.len(), 24);
        assert_eq!(ids_late["Player_001"].human, Some(7_000_000_002));
    }

    #[tokio::test]
    async fn wg_cw_dirty_meta_updates_foreign_realm_without_poisoning_home_namesake() {
        let _guard = UNRECORDED_LOG_LOCK.lock().await;
        let root = std::env::temp_dir().join(format!("potato-radar-cw-dirty-meta-{}", std::process::id()));
        let _clean = CleanDir(root.clone());
        for path in ["model/export/defs", "replays"] {
            std::fs::create_dir_all(root.join(path)).unwrap();
        }
        std::fs::write(root.join("model/export/defs/15_11_0.json"), minimal_roster_defs("15_11_0")).unwrap();
        std::fs::write(
            root.join("expected.json"),
            r#"{"data":{"1":{"average_damage_dealt":50000.0,"average_frags":0.8,"win_rate":50.0},"2":{"average_damage_dealt":50000.0,"average_frags":0.8,"win_rate":50.0}}}"#,
        )
        .unwrap();
        let file = root.join("replays/tempArenaInfo.json");
        std::fs::write(
            &file,
            r#"{"vehicles":[{"id":1,"name":"me","relation":0,"shipId":1},{"id":2,"name":"SharedName","relation":1,"shipId":2}],"matchGroup":"clan","clientVersionFromXml":"15,11,0,1"}"#,
        )
        .unwrap();
        std::fs::write(
            root.join("replays/temp.wowsreplay"),
            wg_roster_stream(&[(1, "me", 2_000_000_001), (2, "SharedName", 500_000_002)], &[]),
        )
        .unwrap();

        let players_json = root.join("players.json");
        let mut cache = cache::PlayerCache::load(Some(players_json.clone()));
        let base_opts = fetch::Options::default();
        let home_fought = fetch::Combat { battles: 999, wins: 500, damage: 50_000_000, frags: 800, survived: 300 };
        let home_namesake = fetch::RawPlayer {
            account_id: Some("2000009999".into()),
            status: fetch::Status::Ready,
            overall: home_fought,
            solo: home_fought,
            karma: Some(11),
            ..fetch::RawPlayer::new("SharedName")
        };
        let p_home = cache.plan(game::Region::Asia, &["SharedName".into()], base_opts, 0);
        cache.store(game::Region::Asia, &p_home, &[home_namesake], base_opts, true);

        let eu_fought = fetch::Combat { battles: 100, wins: 60, damage: 6_000_000, frags: 90, survived: 40 };
        let eu_player = fetch::RawPlayer {
            account_id: Some("500000002".into()),
            status: fetch::Status::Ready,
            overall: eu_fought,
            solo: eu_fought,
            karma: None,
            ..fetch::RawPlayer::new("SharedName")
        };
        let p_eu = cache.plan(game::Region::Eu, &["SharedName".into()], base_opts, 0);
        cache.store(game::Region::Eu, &p_eu, &[eu_player], base_opts, true);
        cache.save().unwrap();

        let mut http = radar_core::api::Http::new(radar_core::api::ApiConfig { spacing: Duration::ZERO, retry_attempts: 0, ..Default::default() }).unwrap();
        http.answer = Some(Arc::new(|_| (Duration::ZERO, Some(serde_json::json!({"status": "ok", "data": {}})))));
        let mut clients = fetch::Clients::new().unwrap();
        clients.vortex = http.clone();
        clients.wg = http.clone();
        clients.yuyuko = http.clone();
        clients.clans = http;

        let state = Arc::new(Mutex::new(Served::default()));
        let mut settle = Settle { settler: Settler::new(root.clone(), root.join("no-replays"), None), current: String::new(), state: state.clone(), learner: None };
        let log_dir = root.join("live-log");
        let opts = fetch::Options { karma: true, yuyuko: true, mode: plan_a::Mode::NoApi };
        let (eu_sent_tx, eu_sent_rx) = tokio::sync::watch::channel(false);

        one_battle_with(
            &file,
            arena::read_arena(&file).unwrap(),
            game::Region::Asia,
            RegionSource::Detected,
            &root,
            opts,
            false,
            None,
            None,
            None,
            &[],
            &state,
            &log_dir,
            &mut settle,
            || true,
            clients,
            move |_clients, target, plan, _opts, tx, refresh| {
                let eu_sent_tx = eu_sent_tx.clone();
                let mut eu_sent_rx = eu_sent_rx.clone();
                async move {
                    if refresh {
                        return;
                    }
                    if target == game::Region::Eu && plan.need_extras[1] {
                        drop(tx.send((1, fetch::Update::Extras(Some(77), Some(None)), false)));
                        let _ = eu_sent_tx.send(true);
                    } else if target == game::Region::Asia && plan.need_stats[0] {
                        let _ = eu_sent_rx.wait_for(|&sent| sent).await;
                        let me = fetch::RawPlayer { account_id: Some("2000000001".into()), status: fetch::Status::Ready, ..fetch::RawPlayer::new("me") };
                        drop(tx.send((0, fetch::Update::Stats(me), false)));
                    }
                }
            },
        )
        .await
        .unwrap();

        let map: serde_json::Value = serde_json::from_slice(&std::fs::read(&players_json).unwrap()).unwrap();
        assert_eq!(map["eu:sharedname"]["player"]["account_id"].as_str(), Some("500000002"));
        assert_eq!(map["eu:sharedname"]["player"]["karma"].as_i64(), Some(77));
        assert_eq!(map["asia:sharedname"]["player"]["account_id"].as_str(), Some("2000009999"));
        assert_eq!(map["asia:sharedname"]["player"]["karma"].as_i64(), Some(11));
        assert_eq!(map["asia:sharedname"]["player"]["overall"]["battles"].as_u64(), Some(999));
    }

    #[test]
    fn wg_alias_wait_policy_and_done_require_every_alias_seat() {
        let alias_arena = arena::parse_arena_bytes(br#"{"playerName":"me","vehicles":[
            {"id":1,"name":"me","relation":0,"shipId":101},
            {"id":2,"name":"Player_001","relation":1,"shipId":102},
            {"id":3,"name":"Player_002","relation":2,"shipId":103}
        ],"matchGroup":"pvp","playersPerTeam":12}"#).unwrap();
        let plain_arena = arena::parse_arena_bytes(br#"{"playerName":"me","vehicles":[
            {"id":1,"name":"me","relation":0,"shipId":101},
            {"id":2,"name":"Player_01","relation":1,"shipId":102}
        ],"matchGroup":"pvp","playersPerTeam":12}"#).unwrap();

        for reg in [game::Region::Asia, game::Region::Eu, game::Region::Na] {
            for src in [RegionSource::Detected, RegionSource::Forced] {
                let has_aliases = alias_arena.vehicles.iter().any(|v| arena::is_streamer_alias(&v.name));
                let wait = if initial_roster_wait(reg, src) == RosterWait::None && reg.is_wg() && has_aliases {
                    RosterWait::Aliases
                } else {
                    initial_roster_wait(reg, src)
                };
                assert_eq!(wait, RosterWait::Aliases);
                assert!(!plain_arena.vehicles.iter().any(|v| arena::is_streamer_alias(&v.name)));
                assert_eq!(initial_roster_wait(reg, src), RosterWait::None);
            }
        }

        let mut partial = HashMap::new();
        partial.insert("me".to_string(), Roster { human: Some(2_000_000_001), has_bot: false });
        partial.insert("Player_001".to_string(), Roster { human: Some(2_000_000_002), has_bot: false });
        assert!(!roster_wait_done(RosterWait::Aliases, &alias_arena, &partial));

        partial.insert("Player_002".to_string(), Roster { human: Some(2_000_000_003), has_bot: false });
        assert!(roster_wait_done(RosterWait::Aliases, &alias_arena, &partial));
    }

    #[tokio::test]
    async fn wg_streamer_mode_suppresses_literal_alias_lookup_and_recovers_late_replay() {
        let _guard = UNRECORDED_LOG_LOCK.lock().await;
        let root = std::env::temp_dir().join(format!("potato-radar-wg-alias-{}", std::process::id()));
        let _clean = CleanDir(root.clone());
        for path in ["model/export/defs", "replays"] {
            std::fs::create_dir_all(root.join(path)).unwrap();
        }
        std::fs::write(root.join("model/export/defs/15_11_0.json"), minimal_roster_defs("15_11_0")).unwrap();
        let file = root.join("replays/tempArenaInfo.json");
        let temp = root.join("replays/temp.wowsreplay");

        let arena_json = br#"{"playerName":"me","vehicles":[
            {"id":1,"name":"me","relation":0,"shipId":101},
            {"id":2,"name":"Player_001","relation":1,"shipId":102},
            {"id":3,"name":"Player_002","relation":2,"shipId":103}
        ],"matchGroup":"pvp","playersPerTeam":12,"clientVersionFromXml":"15,11,0,1"}"#;
        std::fs::write(&file, arena_json).unwrap();
        let arena = arena::parse_arena_bytes(arena_json).unwrap();

        let state = Arc::new(Mutex::new(Served::default()));
        let log_dir = root.join("logs");
        let mut settle = Settle { settler: Settler::new(root.clone(), root.join("no-replays"), None), current: String::new(), state: state.clone(), learner: None };
        let clients = fetch::Clients::new().unwrap();
        let requested_names = Arc::new(Mutex::new(Vec::<(String, Option<String>)>::new()));
        let requested_names_cb = Arc::clone(&requested_names);
        let temp_cb = temp.clone();
        let mut rounds = 0usize;

        one_battle_with(
            &file,
            arena.clone(),
            game::Region::Asia,
            RegionSource::Detected,
            &root,
            fetch::Options::default(),
            false,
            None,
            None,
            None,
            &[],
            &state,
            &log_dir,
            &mut settle,
            move || {
                rounds += 1;
                if rounds == 1 {
                    // Simulate temp.wowsreplay appearing after initial wait timed out.
                    let rows = [
                        (1, "me", 2_000_000_001, 0, 101),
                        (2, "RealAlly", 2_000_000_002, 0, 102),
                        (3, "RealEnemy", 2_000_000_003, 1, 103),
                    ];
                    std::fs::write(&temp_cb, roster_stream_with_packets(&[&rows], false)).unwrap();
                }
                rounds >= 8
            },
            clients,
            move |_clients, _target, plan, _opts, tx, refresh| {
                let requested_names_cb = Arc::clone(&requested_names_cb);
                async move {
                    if refresh {
                        return;
                    }
                    for (i, p) in plan.players.iter().enumerate() {
                        if plan.need_stats[i] {
                            requested_names_cb.lock().unwrap().push((p.name.clone(), p.account_id.clone()));
                            let mut ready = fetch::RawPlayer::new(&p.name);
                            ready.account_id = p.account_id.clone().or_else(|| Some("2000000001".into()));
                            ready.status = fetch::Status::Ready;
                            drop(tx.send((i, fetch::Update::Stats(ready), false)));
                        }
                        if plan.need_extras[i] {
                            drop(tx.send((i, fetch::Update::Extras(None, None), false)));
                        }
                    }
                }
            },
        )
        .await
        .unwrap();

        let calls = requested_names.lock().unwrap().clone();
        assert!(
            !calls.iter().any(|(name, id)| arena::is_streamer_alias(name) && id.is_none()),
            "literal alias name search must never run: {calls:?}"
        );
        assert!(
            calls.iter().any(|(name, id)| name == "Player_001" && id.as_deref() == Some("2000000002")),
            "late replay arrival must recover Player_001 by account_id: {calls:?}"
        );
        assert!(
            calls.iter().any(|(name, id)| name == "Player_002" && id.as_deref() == Some("2000000003")),
            "late replay arrival must recover Player_002 by account_id: {calls:?}"
        );
    }

    #[test]
    fn non_cw_wg_cross_server_keeps_anchored_ids_and_splits_by_realm() {
        use game::Region::{Asia, Eu};
        for group in ["cooperative", "pvp"] {
            let mut arena = arena_of(&[vehicle("_Saki", 0), vehicle("Player_001", 1), vehicle("StrayCn", 2)]);
            arena.match_group = Some(group.into());
            let raw = ids([
                ("_Saki".into(), 2_007_854_337),
                ("Player_001".into(), 749_059_438),
                ("StrayCn".into(), 7_000_000_001),
            ]);
            let (region, kept, dropped) = resolve_battle_roster(Asia, RegionSource::Detected, &arena, raw);
            assert_eq!(region, Asia);
            assert_eq!(dropped, 1, "only non-WG CN id should be dropped in {group}");
            assert_eq!(kept["_Saki"].human, Some(2_007_854_337));
            assert_eq!(kept["Player_001"].human, Some(749_059_438));
            assert!(!kept.contains_key("StrayCn"));

            let cache = cache::PlayerCache::load(None);
            let plan = cache.live_plan(Asia, &arena, fetch::Options::default(), &kept);
            assert!(cw::has_foreign_wg(&plan.players, Asia));
            let buckets = cw::split_wg_plan(Asia, &plan);
            assert_eq!(buckets.len(), 2);
            let asia = &buckets.iter().find(|(r, _)| *r == Asia).unwrap().1;
            let eu = &buckets.iter().find(|(r, _)| *r == Eu).unwrap().1;
            assert_eq!(asia.need_stats, vec![true, false, true]);
            assert_eq!(eu.need_stats, vec![false, true, false]);
        }
    }

    #[test]
    fn non_cw_wg_unanchored_stale_roster_drops_all_ids() {
        use game::Region::Asia;
        let arena = arena_of(&[vehicle("me", 0), vehicle("ally1", 1)]);
        let stale_eu = ids([("me".into(), 676_290_577), ("ally1".into(), 500_000_001)]);
        let (region, kept, dropped) = resolve_battle_roster(Asia, RegionSource::Detected, &arena, stale_eu);
        assert_eq!(region, Asia);
        assert!(kept.is_empty());
        assert_eq!(dropped, 2);
    }

    #[test]
    fn relay_buckets_splits_up_to_three_wg_realms_and_omits_absent_ones() {
        use game::Region::{Asia, Eu, Na};
        let row = |name: &str, id: Option<&str>| {
            let mut p = fetch::RawPlayer::new(name);
            p.account_id = id.map(str::to_string);
            p
        };
        // 0 known ids -> 0 tickets
        assert!(relay_buckets(Asia, false, &[row("Player_001", None)]).is_empty());
        // 1 realm (Asia only) -> 1 ticket
        let one = relay_buckets(Asia, false, &[row("_Saki", Some("2007854337"))]);
        assert_eq!(one, vec![(Asia, vec![2_007_854_337])]);
        // 2 realms (EU first in roster, Asia second) -> home Asia moved first, NA omitted
        let two = relay_buckets(Asia, false, &[row("Player_001", Some("749059438")), row("_Saki", Some("2007854337"))]);
        assert_eq!(two, vec![(Asia, vec![2_007_854_337]), (Eu, vec![749_059_438])]);
        // 3 realms (Asia + EU + NA) -> all 3, home first
        let three = relay_buckets(Asia, true, &[row("Eu", Some("749059438")), row("Na", Some("1000000003")), row("Asia", Some("2007854337"))]);
        assert_eq!(three, vec![(Asia, vec![2_007_854_337]), (Eu, vec![749_059_438]), (Na, vec![1_000_000_003])]);
    }

    #[tokio::test]
    async fn cross_server_wg_battle_issues_per_realm_tickets_only_for_present_realms() {
        use game::Region::Asia;
        let dir = std::env::temp_dir().join(format!("potato-radar-multi-ticket-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let _clean = CleanDir(dir.clone());
        for sub in ["model/export/defs", "replays"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
        std::fs::write(dir.join("model/export/defs/15_11_0.json"), minimal_roster_defs("15_11_0")).unwrap();
        let file = dir.join("replays/tempArenaInfo.json");
        std::fs::write(
            &file,
            r#"{"matchGroup":"cooperative","mapName":"33_new_tierra","dateTime":"21.12.2026 17:32:42","clientVersionFromXml":"15,11,0,13699633","vehicles":[{"name":"_Saki","shipId":"4188976880","relation":0,"id":10},{"name":"Player_001","shipId":"4188977104","relation":1,"id":11}]}"#,
        )
        .unwrap();
        let replay = dir.join("replays/temp.wowsreplay");
        let rows = [
            (10i64, "_Saki", 2_007_854_337i64, 0i64, 4_188_976_880i64),
            (11i64, "Darktwan185", 749_059_438i64, 0i64, 4_188_977_104i64),
        ];
        std::fs::write(&replay, roster_stream_with_packets(&[&rows], false)).unwrap();

        let asia_hit = serde_json::json!({
            "accounts": [{
                "id": 2007854337u64,
                "age": 10,
                "trusted": true,
                "data": {
                    "account": { "hidden": false, "pvp": { "battles": 100, "wins": 60, "damage": 5000000, "frags": 80, "survived": 40 }, "solo": { "battles": 100, "wins": 60, "damage": 5000000, "frags": 80, "survived": 40 }, "karma": null, "base_xp": null, "deep": null },
                    "ships": { "4188976880": { "battles": 100, "wins": 60, "damage": 5000000, "frags": 80, "survived": 40 } }
                }
            }],
            "clans_of": [],
            "ladders": [],
            "ticket": "t-asia"
        })
        .to_string();
        let eu_miss = serde_json::json!({ "accounts": [], "clans_of": [], "ladders": [], "ticket": "t-eu" }).to_string();

        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let mut seen = Vec::new();
            for _ in 0..3 {
                let (mut s, _) = listener.accept().await.unwrap();
                let mut req = Vec::new();
                let mut buf = [0u8; 4096];
                let head_end = loop {
                    let n = s.read(&mut buf).await.unwrap();
                    req.extend_from_slice(&buf[..n]);
                    if let Some(at) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                        break at + 4;
                    }
                };
                let head = String::from_utf8_lossy(&req[..head_end]).to_ascii_lowercase();
                let len: usize = head.lines().find_map(|l| l.strip_prefix("content-length:")).map_or(0, |v| v.trim().parse().unwrap());
                while req.len() < head_end + len {
                    let n = s.read(&mut buf).await.unwrap();
                    req.extend_from_slice(&buf[..n]);
                }
                let path = head.split_whitespace().nth(1).unwrap_or_default().to_string();
                let plain = if len > 0 { relay::gunzip_for_test(&req[head_end..head_end + len]).unwrap() } else { Vec::new() };
                let body: serde_json::Value = serde_json::from_slice(&plain).unwrap_or(serde_json::Value::Null);
                let resp_body = if path == "/v1/lookup" {
                    if body["region"] == "asia" { asia_hit.clone() } else { eu_miss.clone() }
                } else {
                    String::new()
                };
                seen.push((path.clone(), body));
                let status = if path == "/v1/upload" { "204 No Content" } else { "200 OK" };
                let resp = format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}", resp_body.len());
                s.write_all(resp.as_bytes()).await.unwrap();
            }
            seen
        });
        std::fs::write(dir.join(relay::PLACE_FILE), serde_json::json!({"urls": [format!("http://{addr}")], "ca": "", "issued": 1, "public": false}).to_string()).unwrap();
        std::fs::write(dir.join("relay-key.txt"), "1.secret\n").unwrap();
        let relay = Arc::new(Relay::new_plain_for_test(&dir).unwrap());
        relay.warm().await;

        let mut clients = fetch::Clients::new().unwrap();
        clients.vortex.answer = Some(Arc::new(|url: &str| {
            assert!(url.contains("vortex.worldofwarships.eu/api/accounts/749059438/"), "unexpected vortex url: {url}");
            (
                Duration::ZERO,
                Some(serde_json::json!({
                    "status": "ok",
                    "data": { "749059438": { "name": "Darktwan185", "statistics": { "pvp": { "battles": 12, "wins": 6, "damage_dealt": 120000, "frags": 8, "survived_battles": 5 } } } }
                })),
            )
        }));
        clients.wg.answer = Some(Arc::new(|_| (Duration::ZERO, None)));

        let state = Arc::new(Mutex::new(Served::default()));
        let mut settle = Settle { settler: Settler::new(dir.clone(), dir.join("no-replays"), None), current: String::new(), state: state.clone(), learner: None };
        let log_dir = dir.join("live-log");
        one_battle_with(
            &file,
            arena::read_arena(&file).unwrap(),
            Asia,
            RegionSource::Detected,
            &dir,
            fetch::Options { mode: plan_a::Mode::NoApi, ..Default::default() },
            false,
            None,
            Some(&relay),
            None,
            &[],
            &state,
            &log_dir,
            &mut settle,
            || true,
            clients,
            |clients, region, plan, opts, tx, _refresh| async move {
                fetch::fetch_progressive(&clients, region, &plan, opts, |i, u| drop(tx.send((i, u, false)))).await;
            },
        )
        .await
        .unwrap();

        let calls = tokio::time::timeout(Duration::from_secs(3), srv).await.unwrap().unwrap();
        let lookups: Vec<_> = calls.iter().filter(|(p, _)| p == "/v1/lookup").map(|(_, b)| b).collect();
        let uploads: Vec<_> = calls.iter().filter(|(p, _)| p == "/v1/upload").map(|(_, b)| b).collect();
        assert_eq!(lookups.len(), 2, "only Asia and EU lookups should be sent (no NA): {calls:?}");
        assert!(lookups.iter().any(|b| b["region"] == "asia" && b["accounts"] == serde_json::json!([2007854337u64]) && b["most_tasks"].as_u64() > Some(0)));
        assert!(lookups.iter().any(|b| b["region"] == "eu" && b["accounts"] == serde_json::json!([749059438u64]) && b["most_tasks"] == 0));
        assert_eq!(uploads.len(), 1, "only EU miss should upload under EU ticket: {uploads:?}");
        assert_eq!(uploads[0]["ticket"], "t-eu");
        assert_eq!(uploads[0]["stats"][0][0], 749059438u64);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn wait_for_slots_fast_error_does_not_timeout_and_finished_heard_slot_does_not_stall_unheard() {
        tokio::time::pause();

        // Case 1: fast Ok(None) finishes immediately -> answers.is_empty() && !timed_out.
        let asked_at = tokio::time::Instant::now();
        let deadline = asked_at + Duration::from_millis(relay::HEDGE_MS);
        let (_tx1, rx1) = tokio::sync::oneshot::channel();
        let mut slots1 = vec![RelaySlot {
            region: game::Region::Asia,
            heard: Some(rx1),
            late: Some(tokio::spawn(async { None })),
            ticket: None,
            sink: None,
            heard_ok: false,
        }];
        let (answers1, timed_out1) = wait_for_slots(&mut slots1, asked_at, deadline).await;
        assert!(answers1.is_empty() && !timed_out1);

        // Case 2: slot 0 sends heard + finishes quickly while slot 1 stays pending and unheard -> times out around HEDGE_MS.
        let asked_at = tokio::time::Instant::now();
        let deadline = asked_at + Duration::from_millis(relay::HEDGE_MS);
        let (tx0, rx0) = tokio::sync::oneshot::channel();
        let (_tx1, rx1) = tokio::sync::oneshot::channel();
        let ans0 = relay::Answer { ticket: Some("t0".into()), ..Default::default() };
        let late0 = tokio::spawn(async move {
            let _ = tx0.send(());
            tokio::time::sleep(Duration::from_millis(10)).await;
            Some(ans0)
        });
        let late1 = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(relay::HEARD_MS + 1_000)).await;
            None
        });
        let mut slots2 = vec![
            RelaySlot { region: game::Region::Asia, heard: Some(rx0), late: Some(late0), ticket: None, sink: None, heard_ok: false },
            RelaySlot { region: game::Region::Eu, heard: Some(rx1), late: Some(late1), ticket: None, sink: None, heard_ok: false },
        ];
        let (answers2, timed_out2) = wait_for_slots(&mut slots2, asked_at, deadline).await;
        let elapsed = asked_at.elapsed();
        assert!(timed_out2);
        assert_eq!(answers2.len(), 1);
        assert_eq!(answers2[0].ticket.as_deref(), Some("t0"));
        assert!(elapsed >= Duration::from_millis(relay::HEDGE_MS) && elapsed < Duration::from_millis(relay::HEARD_MS), "elapsed: {elapsed:?}");
    }

    #[test]
    fn keep_wg_battle_accounts_handles_guessed_majority_and_rejects_enemy_only_anchor() {
        // Case 1: Guessed, me = Asia, 2 allies = EU -> region = Eu; keeps me's Asia ID and both EU IDs (dropped == 0).
        let arena = arena_of(&[vehicle("me", 0), vehicle("ally1", 1), vehicle("ally2", 1)]);
        let raw = ids([("me".into(), 2_000_000_001), ("ally1".into(), 500_000_001), ("ally2".into(), 500_000_002)]);
        let (region, kept, dropped) = resolve_battle_roster(game::Region::Asia, RegionSource::Guessed, &arena, raw);
        assert_eq!((region, dropped), (game::Region::Eu, 0));
        assert_eq!(kept["me"].human, Some(2_000_000_001));
        assert_eq!(kept["ally1"].human, Some(500_000_001));
        assert_eq!(kept["ally2"].human, Some(500_000_002));

        // Case 2: Detected Asia, me absent, ally1 = EU, enemy1 = Asia -> drops stale EU ally1 (dropped == 1, only enemy1 remains).
        let arena2 = arena_of(&[vehicle("me", 0), vehicle("ally1", 1), vehicle("enemy1", 2)]);
        let raw2 = ids([("ally1".into(), 500_000_001), ("enemy1".into(), 2_000_000_002)]);
        let (region2, kept2, dropped2) = resolve_battle_roster(game::Region::Asia, RegionSource::Detected, &arena2, raw2);
        assert_eq!((region2, dropped2), (game::Region::Asia, 1));
        assert!(!kept2.contains_key("ally1"));
        assert_eq!(kept2["enemy1"].human, Some(2_000_000_002));
    }
}
