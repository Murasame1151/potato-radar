//! One battle of `serve`, from the lineup to the end of its live feed.
use crate::capture::{self, Capture};
use crate::feed::{LiveFeed, Plans, Poll};
use crate::serve::{replay_stamp, Served, Settle};
use crate::{completed, map_id, models_dir};
use anyhow::Result;
use radar_core::api::Http;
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
    job: tokio::task::JoinSet<()>,
}

impl Urgent {
    fn new(sender: Option<Arc<dyn UrgentSender>>, arena: &arena::Arena) -> Self {
        // Any PvE mode (`pve`, `pve_premade`, `pve_tutorial`, ...) skips urgent requests.
        let sender = sender.filter(|_| !arena::pve_group(arena.match_group.as_deref()));
        Self { sender, due: Instant::now() + URGENT_AFTER, fired: false, asked: Vec::new(), out: false, held: Vec::new(), filled: Vec::new(), in_flight: Vec::new(), job: tokio::task::JoinSet::new() }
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
    fn land(&mut self, players: &mut [fetch::RawPlayer], i: usize, update: fetch::Update, aged: &mut Vec<(String, u64)>) -> bool {
        if let fetch::Update::Stats(fresh) = &update {
            self.in_flight.retain(|j| *j != i);
            if let Some(at) = self.filled.iter().position(|j| *j == i) {
                if !matches!(fresh.status, fetch::Status::Ready | fetch::Status::Hidden) {
                    return false;
                }
                self.filled.swap_remove(at);
                aged.retain(|(name, _)| *name != players[i].name);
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
        self.filled.extend(filled.iter().map(|(i, _)| *i));
        self.in_flight.extend(filled.iter().map(|(i, _)| *i).filter(|i| looking.contains(i)));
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
}

pub(crate) async fn one_battle(file: &Path, arena: arena::Arena, region: game::Region, region_source: RegionSource, data: &Path, opts: fetch::Options, personal: bool, plans: Option<&Plans>, relay: Option<&Arc<Relay>>, uploads: &[String], state: &Arc<Mutex<Served>>, log_dir: &Path, settle: &mut Settle, next_battle: impl FnMut() -> bool) -> Result<game::Region> {
    let clients = fetch::Clients::new()?;
    let urgent = relay.map(|r| Arc::clone(r) as Arc<dyn UrgentSender>);
    one_battle_with(file, arena, region, region_source, data, opts, personal, plans, relay, urgent, uploads, state, log_dir, settle, next_battle, clients, |clients, region, plan, opts, tx, refresh| async move {
        let report = |i, update| drop(tx.send((i, update, refresh)));
        fetch::fetch_progressive(&clients, region, &plan, opts, report).await;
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
    let mut tables = (ships::Catalog::load_for(Some(data.join("ships-extra.json")), arena.lesta()), expected::cached(&expected_file).unwrap_or_default());
    let ids: Vec<String> = arena.vehicles.iter().map(|v| v.ship_id.clone()).collect();
    let names: Vec<String> = arena.vehicles.iter().map(|v| v.name.clone()).collect();
    let mut cache = cache::PlayerCache::load(Some(data.join("players.json")));
    let raw_accounts = roster_ids_wait(&arena, data, file, initial_roster_wait(region, region_source)).await;
    eprintln!("录像名单里的账号编号 {} 个 | {:.1}s", raw_accounts.values().filter(|e| e.human.is_some()).count(), secs());
    let passed = region;
    let (region, mut accounts, dropped) = resolve_roster(passed, region_source, &arena.vehicles, raw_accounts);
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
    let mut plan = cache.plan(region, &names, opts, cache::KEEP_SECS);
    plan.know(&arena, &accounts);
    plan.mark_bots(&arena);
    // The shared cache first, waited for HEDGE_MS at most from spawn, HEARD_MS once the server has said it has the list
    // (skipped while resting / hedge-resting, though the lookup still runs for its late ticket and verification tasks):
    // publish the local-cache lineup immediately so slow or down cache servers do not delay it, then wait up to the
    // deadline before starting own fetches. What it has fresh is not fetched, what it has older is shown like a row from
    let asked_at = tokio::time::Instant::now();
    let hedge_deadline = relay.is_some_and(|r| !r.resting() && !r.hedge_resting()).then(|| asked_at + Duration::from_millis(relay::HEDGE_MS));
    let (heard_tx, mut heard) = tokio::sync::oneshot::channel();
    let mut late = relay.map(|r| {
        let (r, ids) = (r.clone(), relay::ids(&plan.players).into_iter().map(|(_, id)| id).collect::<Vec<_>>());
        let clans = if opts.mode == plan_a::Mode::Full { ids.clone() } else { Vec::new() };
        let vortex = clients.vortex.clone();
        tokio::spawn(async move {
            let mut answer = r.lookup_heard(region, ids, clans, Vec::new(), relay::MOST_TASKS, Some(heard_tx)).await;
            // the verification tasks it brought, one at a time beside this battle's own lookups and through their client
            let tasks = answer.as_mut().map(|a| std::mem::take(&mut a.tasks)).unwrap_or_default();
            if !tasks.is_empty() {
                let r = r.clone();
                tokio::spawn(async move { r.check(&vortex, region, tasks).await });
            }
            answer
        })
    });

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
    let first = |players: &[fetch::RawPlayer], (catalog, expected): &(ships::Catalog, expected::ExpectedMap)| {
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
    let lineup = first(&initial.players, &tables);
    *state.lock().unwrap() = Served { battle: Some(serde_json::to_string(&lineup)?), fetching: true, region: Some(region), ..Default::default() };
    /// `Served::fetching` goes back to false however this battle ends: the replay import waits for it.
    struct Fetching<'a>(&'a Mutex<Served>);
    impl Drop for Fetching<'_> {
        fn drop(&mut self) {
            self.0.lock().unwrap_or_else(|e| e.into_inner()).fetching = false;
        }
    }
    let _fetching = Fetching(state);
    eprintln!("{} | {:?} | {} | {} 人 | 阵容 {:.1}s", lineup.date_time, region, lineup.map, arena.vehicles.len(), secs());

    let mut answer = None;
    if let Some(((r, job), deadline)) = relay.zip(late.as_mut()).zip(hedge_deadline) {
        match wait_for_cache(job, &mut heard, asked_at, deadline).await {
            Some(got) => {
                (answer, late) = (got.ok().flatten(), None);
                if answer.is_some() {
                    r.hedged(true);
                }
            }
            None => r.hedged(false),
        }
    }
    let shared = answer.as_ref().map(|a| relay::round(a, &plan.players, opts)).unwrap_or_default();
    let mut changed = false;
    for (i, row) in shared.shown {
        if plan.need_stats[i] {
            (plan.players[i], plan.need_stats[i]) = (row, false);
            changed = true;
        }
    }
    let mut plan = plan.marked();
    let mut fetch_plan = plan.clone();
    for (i, ..) in &shared.fresh {
        fetch_plan.need_stats[*i] = false;
        // as good as a lookup, also over a row of the local cache: kept as one (`keep`), and not refreshed
        plan.need_stats[*i] = true;
    }
    let plan = Arc::new(plan);
    let mut aged: Vec<(String, u64)> = shared.fresh.iter().map(|(i, _, age)| (plan.players[*i].name.clone(), *age)).collect();
    let mut ticket = answer.and_then(|a| a.ticket);
    if !shared.fresh.is_empty() {
        eprintln!("共享缓存给了 {} 人 | {:.1}s", shared.fresh.len(), secs());
    }
    let mut players = plan.players.clone();
    // straight into the rows, before any lookup can land: the urgent request must not take them for missing
    for (i, row, _) in shared.fresh {
        players[i].apply(fetch::Update::Stats(row));
        changed = true;
    }
    if changed {
        publish(&first(&players, &tables))?;
    }

    // The lookups run on their own task and report each player through this channel: rows fill while the
    // rest of this function waits for other things, and seven-day stats keep arriving after the live feed has started.
    // Both end with this function, so nothing can reach the next battle or take request slots beside it.
    let sink = relay.map(|_| Arc::new(Mutex::new(relay::Sink::default())));
    clients.sink = sink.clone();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut lookups = tokio::task::JoinSet::new();
    let mut start = |plan: Arc<fetch::Plan>, refresh: bool| {
        lookups.spawn(fetch_fn(clients.clone(), region, plan, opts, tx.clone(), refresh));
    };
    let mut urgent = Urgent::new(urgent, &arena);
    let mut urgent_rx = None;
    start(Arc::new(fetch_plan), false);
    let mut catalog = tables.0.clone();
    let completing = async {
        let (filled, expected) = tokio::join!(catalog.fill_missing(&clients.wg, region, &ids), expected::load(&clients.wg, &expected_file));
        let expected = completed(filled, expected);
        (catalog, expected)
    };
    tokio::pin!(completing);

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
    let (mut dirty, mut tables_done) = (false, false);
    // rows waiting for the urgent answer alone do not hold the win rate up
    let looking = |players: &[fetch::RawPlayer]| players.iter().any(|p| p.waits("stats") && !p.waits("urgent"));
    while !tables_done || looking(&players) {
        tokio::select! {
            done = &mut completing, if !tables_done => {
                tables = done;
                (dirty, tables_done) = (true, true);
            }
            Some((i, update, _)) = rx.recv() => {
                note(&update, secs(), &mut first_stats, &mut first_extras);
                dirty |= urgent.land(&mut players, i, update, &mut aged);
                urgent_rx = urgent_rx.or_else(|| urgent.send_when_due(&mut players, region));
                dirty |= urgent_rx.is_some();
            }
            _ = tokio::time::sleep_until(urgent.due.into()), if urgent.timed() => {
                urgent.fired = true;
                urgent_rx = urgent_rx.or_else(|| urgent.send_when_due(&mut players, region));
                dirty = true;
            }
            got = async { urgent_rx.as_mut().expect("guarded").await }, if urgent_rx.is_some() => {
                urgent_rx = None;
                for (i, age) in urgent.answer(got, &mut players, opts) {
                    aged.push((players[i].name.clone(), age));
                }
                dirty = true;
            }
            _ = tick.tick(), if dirty => {
                publish(&first(&players, &tables))?;
                dirty = false;
            }
        }
    }
    urgent.finish_initial();
    let (catalog, expected) = (std::cell::RefCell::new(tables.0), tables.1);
    let mut win = win::WinProbability::default();
    let render = |players: &[fetch::RawPlayer], win: &win::WinProbability| {
        let mut view = build(players, &catalog.borrow(), &expected);
        view.win = win.clone();
        view
    };

    // every player's stats are in: the win rates, and the log (this view has everything the predictions depend on)
    let mut view = render(&players, &win);
    // rows waiting for the urgent answer alone wait in their own row, not the whole panel
    view.pending.retain(|what| what != "stats");
    // no roster yet, so everyone counts as solo until the live feed has read it
    let plan_a = plans.map(|p| p.mode);
    let session = seat::Session::from_history(log_dir, &data.join("history-results.json"), &expected, &view.date_time);
    let predict = |view: &battle::BattleView| prediction(plan_a, &for_models(view), map_id(&arena), &session, personal.then_some(data));
    let (first_win, branch) = predict(&view);
    win = first_win;
    view.win = win.clone();
    let mut battle = publish(&view)?;
    let uploading = relay.is_some() && arena.match_group.as_deref().is_some_and(|g| uploads.iter().any(|u| u == g));
    let log_file = log_path(log_dir, &arena, &view.date_time, uploading);
    // what the models are given of everyone, kept beside the battle: the personal correction learns from this alone
    let seats_of = |view: &battle::BattleView| serde_json::to_string(&seat::plan_view(&for_models(view), &session)).unwrap_or_else(|_| "null".into());
    let mut seats = seats_of(&view);
    let mut capture = Capture::default();
    if arena.recorded() || uploading && arena::operation(arena.match_group.as_deref()) {
        capture = Capture::new(&arena, region, "live", plan_a, personal, &catalog.borrow(), &expected);
        capture.snapshot(&seats, capture::history(&players, &arena, &catalog.borrow()), win.margin, None, 0, branch);
    }
    let (log_file, mut log) = match check_log_dir(data, &log_file).and_then(|()| write_log(&log_file, &battle, &seats, &[], &capture.data)) {
        Ok(file) => (Some(log_file), Some(file)),
        Err(e) => {
            eprintln!("留底没写进去，本局只显示不留底: {e:#}");
            (None, None)
        }
    };
    if let Some(r) = relay.filter(|_| log_file.is_some() && uploading && (arena.recorded() || arena::operation(arena.match_group.as_deref()))) {
        let head = serde_json::from_str::<serde_json::Value>(&format!("{{\"battle\":{battle}}}")).ok();
        let told = head.and_then(|h| upload::registration(&h, arena.match_group.as_deref()?, region.code()));
        if let Some(told) = told {
            let r = r.clone();
            tokio::spawn(async move { r.register(told).await });
        }
    }
    let keep = |cache: &mut cache::PlayerCache, players: &[fetch::RawPlayer], aged: &[(String, u64)], extras_done: bool| {
        cache.store(region, &plan, players, opts, extras_done);
        for (name, age) in aged {
            cache.backdate(region, name, *age);
        }
        // loaded when the battle began: what the replay import saved since stays
        if let Err(e) = cache.merge_save() {
            eprintln!("玩家缓存保存失败: {e:#}");
        }
    };
    keep(&mut cache, &players, &aged, false);
    send_up(relay, &mut ticket, &mut late, &sink).await;
    eprintln!("战绩和赛前 {win:?} | 第一行 {:.1}s，全部 {:.1}s，没拉到 {} 人", first_stats.unwrap_or_default(), secs(), failed(&players));

    // who came from the cache is brought up to date now that nobody is waiting; `refreshing` = answers still to come
    let mut refreshing = 0;
    if let Some(plan) = plan.refresh(opts) {
        refreshing = plan.need_stats.iter().chain(&plan.need_extras).filter(|n| **n).count();
        eprintln!("刷新缓存里的 {} 人，{:.1}s", plan.need_stats.iter().filter(|n| **n).count(), secs());
        start(Arc::new(plan), true);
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
    let mut feed = LiveFeed::open(&arena, &view, &models_dir(data), Some(&game::live_replay(file)), &expected_file, plan_feed).map_err(|e| eprintln!("这一局没有实况: {e:#}")).ok();
    if let Some(f) = feed.as_mut().filter(|_| log.is_some() && !capture.data.is_null()) {
        f.capture();
    }
    // the closing stake of the feed once it is over (`close`)
    let mut tail: Option<String> = None;
    if let Some((feed, game)) = feed.as_mut().zip(radar_core::streamer::game_of(file)) {
        feed.streamer(radar_core::streamer::read(game));
    }
    let mut refetch = fetch::Refetch::default();
    // Ships the catalogue still lacks (the one request failed, or WG left them out of its answer) are asked for again
    // beside the live feed: until they are known they count as nameless and without a tier. Ends with this function.
    let (ship_tx, mut ship_rx) = tokio::sync::mpsc::unbounded_channel();
    let mut ship_lookup = tokio::task::JoinSet::new();
    let lacking = catalog.borrow().missing(&ids).len();
    if lacking > 0 && arena.lesta() {
        eprintln!("莱服船表里缺 {lacking} 条船，不查 WG 百科，按相似的船顶替");
    } else if lacking > 0 {
        eprintln!("船表里缺 {lacking} 条船，过 {} 秒再查", SHIP_RETRY_SECS[0]);
        ship_lookup.spawn(retry_ships(catalog.borrow().clone(), clients.wg.clone(), region, ids.clone(), lacking, ship_tx));
    }
    let mut fetching = true; // something was on its way at the last look
    loop {
        let (mut dirty, mut rescore, mut round, was_refreshing) = (false, false, false, refreshing > 0);
        let (mut ships_found, mut late_came) = (false, false);
        // a finished lookup leaves its set, after it has sent: an empty set has delivered (read just below) or failed
        for jobs in [&mut ranked_job, &mut full_job, &mut ship_lookup] {
            while jobs.try_join_next().is_some() {}
        }
        while let Ok(found) = ship_rx.try_recv() {
            *catalog.borrow_mut() = found;
            (dirty, rescore, ships_found) = (true, true, true);
            eprintln!("船表补上了，还缺 {} 条 | {:.1}s", catalog.borrow().missing(&ids).len(), secs());
        }
        if let Ok(found) = ranked_rx.try_recv() {
            eprintln!("排位数据到了，{} 人 | {:.1}s", found.len(), secs());
            *ranked.borrow_mut() = found;
            // the models read the ranked numbers from here on
            (dirty, rescore, late_came) = (true, true, true);
        }
        if let Ok(Some(full)) = full_rx.try_recv() {
            eprintln!("军团和深层战绩到了，补上 {} 人，缺 {} 项 | {:.1}s", full.filled.len(), full.missing, secs());
            for (i, update) in full.filled {
                players[i].apply(update);
            }
            if let Some(feed) = &mut feed {
                feed.full(full.inputs, full.missing);
            }
            (dirty, rescore, late_came) = (true, true, true);
        }
        if let Some(rx) = urgent_rx.as_mut() {
            match rx.try_recv() {
                Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {}
                got => {
                    urgent_rx = None;
                    for (i, age) in urgent.answer(got, &mut players, opts) {
                        aged.push((players[i].name.clone(), age));
                        (rescore, round) = (true, true);
                    }
                    dirty = true;
                }
            }
        }
        while let Ok((i, update, refresh)) = rx.try_recv() {
            let stats = matches!(update, fetch::Update::Stats(_));
            if refresh {
                refreshing -= 1;
                if !players[i].refresh(update) {
                    continue; // failed: the cached numbers stay
                }
                cache.refreshed(region, &players[i], opts, stats);
            } else {
                note(&update, secs(), &mut first_stats, &mut first_extras);
                if !urgent.land(&mut players, i, update, &mut aged) {
                    continue; // a late failure under what the urgent answer filled
                }
                round |= stats;
            }
            rescore |= stats;
            dirty = true;
        }
        if rescore {
            let view = render(&players, &win);
            let (updated, branch) = predict(&view);
            win = updated;
            seats = seats_of(&view);
            if !capture.data.is_null() {
                let before = state.lock().unwrap().live.len();
                let second = feed.as_ref().and_then(LiveFeed::second);
                if ships_found {
                    capture.table_change(&catalog.borrow(), &expected, second, before);
                }
                capture.snapshot(&seats, capture::history(&players, &arena, &catalog.borrow()), win.margin, second, before, branch);
            }
            // the live estimate starts from the same numbers; the lines already given stay as they were
            if let Some(feed) = &mut feed {
                feed.update(&for_models(&view));
            }
            eprintln!("新战绩到货 | 还缺 {} 人，赛前 {win:?}，{:.1}s", failed(&players), secs());
        } else if dirty && !capture.data.is_null() {
            // Extras (including recent / deep) can arrive without a model update.
            let before = state.lock().unwrap().live.len();
            capture.snapshot(&seats, capture::history(&players, &arena, &catalog.borrow()), None, feed.as_ref().and_then(LiveFeed::second), before, "stats_only");
        }
        let asked = std::mem::take(&mut state.lock().unwrap().refresh);
        if let Some(plan) = refetch.next(&players, opts, asked, Instant::now()) {
            eprintln!("{} | {} 人，{:.1}s", if asked { "手动刷新" } else { "自动重试" }, plan.need_stats.iter().filter(|n| **n).count(), secs());
            players = plan.players.clone();
            start(Arc::new(plan), false);
            (dirty, fetching) = (true, true);
        }
        if dirty {
            let mut view = render(&players, &win);
            // the win rates exist: rows being asked for again must not send the whole panel back to waiting
            view.pending.retain(|what| what != "stats");
            battle = publish(&view)?;
        }
        // a round's stats, the refresh, the ranked numbers or the full mode's, or everything asked for, have landed: the
        // cache, and the log's first line as the battle now stands (not before the rows the urgent answer filled are in)
        let complete = fetching && urgent.lookups_over(&players) && players.iter().all(|p| p.pending.is_empty());
        let refreshed = was_refreshing && refreshing == 0;
        if complete || refreshed || ships_found || late_came || round && urgent.lookups_over(&players) {
            keep(&mut cache, &players, &aged, complete || !fetching);
            send_up(relay, &mut ticket, &mut late, &sink).await;
            if let Some(path) = &log_file {
                match check_log_dir(data, path).and_then(|()| write_log(path, &battle, &seats, &[state.lock().unwrap().live.as_slice(), tail.as_slice()].concat(), &capture.data)) {
                    Ok(file) => log = Some(file),
                    Err(e) => eprintln!("留底没更新: {e:#}"),
                }
            }
        }
        if refreshed {
            eprintln!("缓存刷新完 | {:.1}s", secs());
        }
        // shortcut: one roster snapshot misses late recoveries, revisit with the minute-5 fallback policy.
        if let Some(tx) = full_tx.take_if(|_| complete) {
            let (clients, players, file, relay) = (clients.clone(), players.clone(), data.join("clans.json"), relay.cloned());
            full_job.spawn(async move { drop(tx.send(full_inputs(&clients, region, &players, opts, file, &fetch::FULL_TRIES, relay).await)) });
        }
        if let Some(tx) = ranked_tx.take_if(|_| complete) {
            let asked: Vec<(String, String)> = players.iter().zip(&arena.vehicles).filter_map(|(p, v)| Some((p.account_id.clone()?, v.ship_id.clone()))).collect();
            let (clients, expected) = (clients.clone(), expected.clone());
            ranked_job.spawn(async move { drop(tx.send(fetch::ranked::fetch_ranked(&clients, region, &asked, &expected).await)) });
        }
        if !fetching && refreshing == 0 {
            state.lock().unwrap().fetching = false; // nothing more goes into the player cache from here
        }
        if complete {
            fetching = false;
            eprintln!("全部拉完 | 第一个人品或七天 {:.1}s，{:.1}s", first_extras.unwrap_or_default(), secs());
        }
        // Flush once, before the settler can append. Keep the original stake and log on a failed rewrite.
        let mut finish = |f: Option<LiveFeed>, log: &mut Option<std::fs::File>, tail: &mut Option<String>, interrupted: bool| {
            let Some(mut f) = f else { return };
            if !interrupted {
                close(&mut f, log, tail);
            }
            if let Some((path, open)) = log_file.as_ref().zip(log.as_ref()).filter(|_| !capture.data.is_null()) {
                capture.finish(&mut f, &catalog.borrow(), interrupted);
                match check_log_dir(data, path).and_then(|()| finish_log(path, open, &capture.data)) {
                    Ok(file) => *log = Some(file),
                    Err(e) => eprintln!("采集数据没写进留底: {e:#}"),
                }
            }
        };
        match feed.as_mut().map(LiveFeed::poll) {
            Some(Ok(Poll::Line(line))) => {
                let frame = serde_json::from_value(line["live"].clone()).ok();
                let line = line.to_string();
                if let Some(file) = log.as_mut() {
                    if let Err(e) = writeln!(file, "{line}") {
                        eprintln!("留底没写进去: {e}");
                        log = None;
                    }
                }
                let mut state = state.lock().unwrap();
                state.live.push(line);
                state.frames.extend(frame);
            }
            Some(Ok(Poll::Ended)) => {
                finish(feed.take(), &mut log, &mut tail, false);
            }
            Some(Err(e)) => {
                eprintln!("实况中断: {e:#}");
                finish(feed.take(), &mut log, &mut tail, true);
            }
            // A renamed replay can stay open at EOF forever without being truncated.
            Some(Ok(Poll::Idle)) | None if next_battle() => {
                finish(feed.take(), &mut log, &mut tail, false);
                if urgent.release(&mut players) {
                    let mut view = render(&players, &win);
                    view.pending.retain(|what| what != "stats");
                    battle = publish(&view)?;
                    if let Some(path) = &log_file {
                        if let Err(e) = check_log_dir(data, path).and_then(|()| write_log(path, &battle, &seats, &[state.lock().unwrap().live.as_slice(), tail.as_slice()].concat(), &capture.data)) {
                            eprintln!("留底没更新: {e:#}");
                        }
                    }
                }
                if fetching || refreshing > 0 {
                    keep(&mut cache, &players, &aged, !fetching); // what had landed by now
                    if let Some(path) = &log_file {
                        if let Err(e) = check_log_dir(data, path).and_then(|()| write_log(path, &battle, &seats, &[state.lock().unwrap().live.as_slice(), tail.as_slice()].concat(), &capture.data)) {
                            eprintln!("留底没更新: {e:#}");
                        }
                    }
                }
                send_up(relay, &mut ticket, &mut late, &sink).await;
                return Ok(region);
            }
            Some(Ok(Poll::Idle)) => {}
            // without a feed: once the ranked numbers, the full mode's and the ships asked for again are in the log too
            None if !fetching && refreshing == 0 && failed(&players) == 0 && ranked_job.is_empty() && full_job.is_empty() && ship_lookup.is_empty() => {
                send_up(relay, &mut ticket, &mut late, &sink).await;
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

/// A `temp.wowsreplay` older than the arena file by more than this belongs to a previous battle.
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
    }
}

/// How long a China server battle waits for the roster in temp.wowsreplay: its vortex finds nobody by name.
const CN_ROSTER_WAIT: Duration = Duration::from_secs(20);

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

async fn roster_ids_wait(arena: &arena::Arena, data: &Path, file: &Path, wait: RosterWait) -> HashMap<String, Roster> {
    let version = arena.client_version_from_xml.as_deref().unwrap_or_default();
    let arena_mtime = std::fs::metadata(file).and_then(|m| m.modified()).ok();
    let until = Instant::now() + if wait == RosterWait::None { Duration::ZERO } else { CN_ROSTER_WAIT };
    loop {
        // no definitions for this client: its roster cannot be read, however long it is waited for
        let Ok(defs) = live::Defs::load(&models_dir(data).join("defs"), version) else { return HashMap::new() };
        let replay_path = game::live_replay(file);
        let replay_mtime = std::fs::metadata(&replay_path).and_then(|m| m.modified()).ok();
        let fresh = arena_mtime.zip(replay_mtime).is_none_or(|(a, r)| replay_is_fresh(a, r));
        let ids = if fresh {
            let mut stream = std::fs::read(&replay_path).ok().filter(|b| !b.is_empty());
            if let Some(b) = stream.as_mut().filter(|_| live::lesta::is_client(version)) {
                live::lesta::renumber_all(b);
            }
            let decoded = stream.map(|b| live::replay::accounts(defs, &b)).unwrap_or_default();
            filter_battle_roster(&arena.vehicles, decoded)
        } else {
            HashMap::new()
        };
        if roster_wait_done(wait, arena, &ids) || Instant::now() >= until {
            return ids;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// Asks for the `left` ships among `ids` the catalogue lacks after each wait of `SHIP_RETRY_SECS`, and sends the
/// catalogue on whenever it knows more.
async fn retry_ships(mut catalog: ships::Catalog, wg: Http, region: game::Region, ids: Vec<String>, mut left: usize, found: UnboundedSender<ships::Catalog>) {
    for wait in SHIP_RETRY_SECS {
        tokio::time::sleep(Duration::from_secs(wait)).await;
        if let Err(e) = catalog.fill_missing(&wg, region, &ids).await {
            eprintln!("船表补全失败: {e:#}");
        }
        let now = catalog.missing(&ids).len();
        if now < left {
            drop(found.send(catalog.clone()));
        }
        left = now;
        if left == 0 {
            return;
        }
    }
    eprintln!("船表里仍缺 {left} 条船，这一局不再查");
}

/// `fetch::fetch_full_inputs` with the clan cache in `file`, whose disk I/O leaves the runtime's other work running.
pub(crate) async fn full_inputs(clients: &fetch::Clients, region: game::Region, players: &[fetch::RawPlayer], opts: fetch::Options, file: std::path::PathBuf, tries: &[Duration], relay: Option<Arc<Relay>>) -> Option<fetch::FullFetch> {
    let mut clans = tokio::task::block_in_place(|| cache::ClanCache::load(Some(file)));
    if let Some(r) = relay.filter(|_| opts.mode == plan_a::Mode::Full) {
        let ids: Vec<u64> = players.iter().filter_map(|p| p.clan.as_ref()?.clan_id).filter(|c| *c > 0 && clans.get(region, *c).is_none()).map(|c| c as u64).collect();
        if let Ok(Some(a)) = tokio::time::timeout(Duration::from_secs(3), r.lookup(region, Vec::new(), Vec::new(), ids, 0)).await {
            for h in a.ladders.into_iter().filter(|h| h.fresh(relay::LADDER_FRESH) && relay::ladder_sound(&h.data) && h.id == h.data.clan_id as u64) {
                clans.insert_aged(region, h.data, h.age);
            }
        }
    }
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
    let got = fetch::fetch_full_inputs(clients, region, players, opts, now, &mut clans, tries).await;
    if let Err(e) = tokio::task::block_in_place(|| clans.save()) {
        eprintln!("军团缓存保存失败: {e:#}");
    }
    got
}

/// What this battle fetched from vortex goes to the shared cache under its lookup's ticket, also when that answer
/// came after the hedge; without a ticket it is dropped (the cache would not take it).
async fn send_up(relay: Option<&Arc<Relay>>, ticket: &mut Option<String>, late: &mut Option<tokio::task::JoinHandle<Option<relay::Answer>>>, sink: &Option<Arc<Mutex<relay::Sink>>>) {
    let (Some(r), Some(sink)) = (relay, sink) else { return };
    if let Some(job) = late.take_if(|j| j.is_finished()) {
        *ticket = job.await.ok().flatten().and_then(|a| a.ticket);
    }
    // no ticket yet: what was fetched stays in the sink for a late answer that brings one
    let Some(t) = ticket.clone() else { return };
    let got = std::mem::take(&mut *sink.lock().unwrap());
    let r = r.clone();
    tokio::spawn(async move { r.upload(&t, got.stats, got.clans, got.deltas).await });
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
        let data = std::env::temp_dir().join(format!("potato-radar-first-rows-{}", std::process::id()));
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

        // polled once: as far as it gets without an answer from the network
        let first_shown = || async {
            let state = Arc::new(Mutex::new(Served::default()));
            let mut settle = Settle { settler: Settler::new(data.clone(), data.join("no-replays"), None), current: String::new(), state: state.clone(), learner: None };
            let battle = one_battle(&file, arena::read_arena(&file).unwrap(), region, RegionSource::Detected, &data, opts, false, None, None, &[], &state, &data, &mut settle, || true);
            assert!(tokio::time::timeout(Duration::ZERO, battle).await.is_err());
            let shown = state.lock().unwrap().battle.take().unwrap();
            serde_json::from_str::<serde_json::Value>(&shown).unwrap()
        };
        let shown = first_shown().await;
        std::fs::remove_file(&expected).unwrap();
        let without = &first_shown().await["allies"]["players"][0];
        std::fs::remove_dir_all(&data).unwrap();
        let (a, b) = (&shown["allies"]["players"][0], &shown["enemies"]["players"][0]);
        assert!(a["pending"] == serde_json::json!([]) && b["pending"] == serde_json::json!([]), "{a}\n{b}");
        assert!(a["score"].is_number() && b["overall"]["battles"] == 100 && b["ship"]["name"] == "Unknown ship");
        // without any expected values: the stats, and no score
        assert!(without["overall"]["battles"] == 100 && without["score"].is_null() && without["pending"] == serde_json::json!([]), "{without}");
        // no win rate yet: that one waits for the complete tables
        assert!(shown["win"]["margin"].is_null() && shown["pending"] == serde_json::json!(["stats"]));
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
        let mut aged = vec![("A".to_string(), 30)];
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
        let recent = fetch::Recent { days: 7, battles: 10, win_rate: 55.0, avg_damage: 60_000.0, pr: Some(1500.0) };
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
        let mut aged = vec![("A".to_string(), 120)];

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
                "player": {"0": "id", "1": "name", "2": "accountDBID"},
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
}
