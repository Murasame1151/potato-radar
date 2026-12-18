//! One battle of `serve`, from the lineup to the end of its live feed.
use crate::feed::{LiveFeed, Plans, Poll};
use crate::serve::{replay_stamp, Served, Settle};
use crate::{completed, map_id, models_dir};
use anyhow::Result;
use radar_core::api::Http;
use radar_core::plan_a::{self, seat};
use radar_core::relay::{self, Relay};
use radar_core::{arena, battle, cache, expected, fetch, game, history, live, seen, ships, upload, win};
use std::collections::HashMap;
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

pub(crate) async fn one_battle(file: &Path, arena: arena::Arena, region: game::Region, data: &Path, opts: fetch::Options, personal: bool, plans: Option<&Plans>, relay: Option<&Arc<Relay>>, uploads: &[String], state: &Arc<Mutex<Served>>, log_dir: &Path, settle: &mut Settle, next_battle: impl FnMut() -> bool) -> Result<()> {
    let clients = fetch::Clients::new()?;
    let urgent = relay.map(|r| Arc::clone(r) as Arc<dyn UrgentSender>);
    one_battle_with(file, arena, region, data, opts, personal, plans, relay, urgent, uploads, state, log_dir, settle, next_battle, clients, |clients, region, plan, opts, tx, refresh| async move {
        let report = |i, update| drop(tx.send((i, update, refresh)));
        fetch::fetch_progressive(&clients, region, &plan, opts, report).await;
    })
    .await
}

#[allow(clippy::too_many_arguments)]
async fn one_battle_with<F, Fut>(file: &Path, arena: arena::Arena, region: game::Region, data: &Path, opts: fetch::Options, personal: bool, plans: Option<&Plans>, relay: Option<&Arc<Relay>>, urgent: Option<Arc<dyn UrgentSender>>, uploads: &[String], state: &Arc<Mutex<Served>>, log_dir: &Path, settle: &mut Settle, mut next_battle: impl FnMut() -> bool, mut clients: fetch::Clients, mut fetch_fn: F) -> Result<()>
where
    F: FnMut(fetch::Clients, game::Region, Arc<fetch::Plan>, fetch::Options, UnboundedSender<(usize, fetch::Update, bool)>, bool) -> Fut,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let started = Instant::now();
    let secs = || started.elapsed().as_secs_f64();
    let opts = opts.of(&arena);
    let expected_file = data.join("expected.json");
    // what is on disk, until the network has completed it
    let mut tables = (ships::Catalog::load(Some(data.join("ships-extra.json"))), expected::cached(&expected_file).unwrap_or_default());
    let ids: Vec<String> = arena.vehicles.iter().map(|v| v.ship_id.clone()).collect();
    let names: Vec<String> = arena.vehicles.iter().map(|v| v.name.clone()).collect();
    let mut cache = cache::PlayerCache::load(Some(data.join("players.json")));
    let accounts = roster_ids(&arena, data, file, region).await;
    eprintln!("录像名单里的账号编号 {} 个 | {:.1}s", accounts.len(), secs());
    let mut plan = cache.plan(region, &names, opts, cache::KEEP_SECS);
    plan.know(&accounts);
    // The shared cache first, waited for HEDGE_MS at most: what it has fresh is not fetched, what it has older is shown
    let mut late = relay.map(|r| {
        let (r, ids) = (r.clone(), relay::ids(&plan.players).into_iter().map(|(_, id)| id).collect::<Vec<_>>());
        let clans = if opts.mode == plan_a::Mode::Full { ids.clone() } else { Vec::new() };
        tokio::spawn(async move { r.lookup(region, ids, clans, Vec::new()).await })
    });
    let mut answer = None;
    if let Some(job) = late.as_mut() {
        if let Ok(got) = tokio::time::timeout(Duration::from_millis(relay::HEDGE_MS), job).await {
            (answer, late) = (got.ok().flatten(), None);
        }
    }
    let shared = answer.as_ref().map(|a| relay::round(a, &plan.players, opts)).unwrap_or_default();
    for (i, row) in shared.shown {
        if plan.need_stats[i] {
            (plan.players[i], plan.need_stats[i]) = (row, false);
        }
    }
    let plan = Arc::new(plan.marked());
    let mut fetch_plan = (*plan).clone();
    for (i, ..) in &shared.fresh {
        fetch_plan.need_stats[*i] = false;
    }
    let mut aged: Vec<(String, u64)> = shared.fresh.iter().map(|(i, _, age)| (plan.players[*i].name.clone(), *age)).collect();
    let mut ticket = answer.and_then(|a| a.ticket);
    if !shared.fresh.is_empty() {
        eprintln!("共享缓存给了 {} 人 | {:.1}s", shared.fresh.len(), secs());
    }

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
    let mut players = plan.players.clone();
    let lineup = first(&players, &tables);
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
    start(Arc::new(fetch_plan), false);
    for (i, row, _) in shared.fresh {
        drop(tx.send((i, fetch::Update::Stats(row), false)));
    }
    let mut catalog = tables.0.clone();
    let completing = async {
        let (filled, expected) = tokio::join!(catalog.fill_missing(&clients.wg, region, &ids), expected::load(&clients.wg, &expected_file));
        let expected = completed(filled, expected);
        (catalog, expected)
    };
    tokio::pin!(completing);

    let publish = |view: &battle::BattleView| -> Result<String> {
        let battle = serde_json::to_string(view)?;
        state.lock().unwrap().battle = Some(battle.clone());
        Ok(battle)
    };
    let waits = |players: &[fetch::RawPlayer], what: &str| players.iter().filter(|p| p.waits(what)).count();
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
    while !tables_done || waits(&players, "stats") > 0 {
        tokio::select! {
            done = &mut completing, if !tables_done => {
                tables = done;
                (dirty, tables_done) = (true, true);
            }
            Some((i, update, _)) = rx.recv() => {
                note(&update, secs(), &mut first_stats, &mut first_extras);
                players[i].apply(update);
                dirty = true;
            }
            _ = tick.tick(), if dirty => {
                publish(&first(&players, &tables))?;
                dirty = false;
            }
        }
    }
    let (catalog, expected) = (std::cell::RefCell::new(tables.0), tables.1);
    let mut win = win::WinProbability::default();
    let render = |players: &[fetch::RawPlayer], win: &win::WinProbability| {
        let mut view = build(players, &catalog.borrow(), &expected);
        view.win = win.clone();
        view
    };

    // every player's stats are in: the win rates, and the log (this view has everything the predictions depend on)
    let mut view = render(&players, &win);
    // no roster yet, so everyone counts as solo until the live feed has read it
    let plan_a = plans.map(|p| p.mode);
    let session = seat::Session::from_history(log_dir, &data.join("history-results.json"), &expected, &view.date_time);
    let predict = |view: &battle::BattleView| forecast(plan_a, &for_models(view), map_id(&arena), &session, personal.then_some(data));
    win = predict(&view);
    view.win = win.clone();
    let mut battle = publish(&view)?;
    let uploading = relay.is_some() && arena.match_group.as_deref().is_some_and(|g| uploads.iter().any(|u| u == g));
    let log_file = log_path(log_dir, &arena, &view.date_time, uploading);
    if let Some(dir) = log_file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // what the models are given of everyone, kept beside the battle: the personal correction learns from this alone
    let seats_of = |view: &battle::BattleView| serde_json::to_string(&seat::plan_view(&for_models(view), &session)).unwrap_or_else(|_| "null".into());
    let mut seats = seats_of(&view);
    let mut log = write_log(&log_file, &battle, &seats, &[])?;
    if let Some(r) = relay.filter(|_| uploading && (arena.recorded() || arena::operation(arena.match_group.as_deref()))) {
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
        if let Err(e) = cache.save() {
            eprintln!("玩家缓存保存失败: {e:#}");
        }
    };
    keep(&mut cache, &players, &aged, false);
    send_up(relay, &mut ticket, &mut late, &sink).await;
    eprintln!("战绩和赛前 {win:?} | 第一行 {:.1}s，全部 {:.1}s，没拉到 {} 人", first_stats.unwrap_or_default(), secs(), failed(&players));

    // One urgent request per battle if the normal path (including retries & proxy fallback) left any player failed or not found.
    let mut urgent_asked: Vec<(usize, relay::UrgentPlayer)> = Vec::new();
    let mut urgent_saved_err: Vec<(usize, Option<String>)> = Vec::new();
    let (urgent_tx, mut urgent_rx) = tokio::sync::oneshot::channel::<relay::UrgentOutcome>();
    let mut urgent_job = tokio::task::JoinSet::new();
    if let Some(u) = urgent.filter(|u| u.can_send()) {
        urgent_asked = relay::urgent_players(&players);
        if !urgent_asked.is_empty() {
            for (i, _) in &urgent_asked {
                let p = &mut players[*i];
                urgent_saved_err.push((*i, p.error.clone()));
                for what in ["stats", "urgent"] {
                    if !p.waits(what) {
                        p.pending.push(what.into());
                    }
                }
                p.error = Some("服务器代查中".into());
            }
            let mut view = render(&players, &win);
            view.pending.retain(|what| what != "stats");
            battle = publish(&view)?;
            let req_players: Vec<relay::UrgentPlayer> = urgent_asked.iter().map(|(_, u)| u.clone()).collect();
            eprintln!("发起紧急代查 {} 人 | {:.1}s", req_players.len(), secs());
            urgent_job.spawn(async move { drop(urgent_tx.send(u.send_urgent(region, req_players).await)) });
        }
    }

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
    if lacking > 0 {
        eprintln!("船表里缺 {lacking} 条船，过 {} 秒再查", SHIP_RETRY_SECS[0]);
        ship_lookup.spawn(retry_ships(catalog.borrow().clone(), clients.wg.clone(), region, ids.clone(), lacking, ship_tx));
    }
    let restore_urgent = |players: &mut [fetch::RawPlayer], saved: &mut Vec<(usize, Option<String>)>| {
        for (i, saved_err) in saved.drain(..) {
            players[i].pending.retain(|w| w != "stats" && w != "urgent");
            if matches!(players[i].status, fetch::Status::Unavailable | fetch::Status::NotFound) {
                players[i].error = saved_err;
            }
        }
    };
    let mut fetching = true; // something was on its way at the last look
    loop {
        let (mut dirty, mut rescore, mut round, was_refreshing) = (false, false, false, refreshing > 0);
        let mut ships_found = false;
        while let Ok(found) = ship_rx.try_recv() {
            *catalog.borrow_mut() = found;
            (dirty, rescore, ships_found) = (true, true, true);
            eprintln!("船表补上了，还缺 {} 条 | {:.1}s", catalog.borrow().missing(&ids).len(), secs());
        }
        if let Ok(found) = ranked_rx.try_recv() {
            eprintln!("排位数据到了，{} 人 | {:.1}s", found.len(), secs());
            *ranked.borrow_mut() = found;
            // the models read the ranked numbers from here on
            (dirty, rescore) = (true, true);
        }
        if let Ok(Some(full)) = full_rx.try_recv() {
            eprintln!("军团和深层战绩到了，补上 {} 人，缺 {} 项 | {:.1}s", full.filled.len(), full.missing, secs());
            for (i, update) in full.filled {
                players[i].apply(update);
            }
            if let Some(feed) = &mut feed {
                feed.full(full.inputs, full.missing);
            }
            (dirty, rescore) = (true, true);
        }
        match urgent_rx.try_recv() {
            Ok(outcome) => {
                restore_urgent(&mut players, &mut urgent_saved_err);
                match outcome {
                    relay::UrgentOutcome::Answer(ans) => {
                        let filled = relay::apply_urgent(&ans, &urgent_asked, &mut players, opts);
                        if !filled.is_empty() {
                            eprintln!("紧急代查补上 {} 人 | {:.1}s", filled.len(), secs());
                            for (i, age) in filled {
                                aged.push((players[i].name.clone(), age));
                            }
                            rescore = true;
                            round = true;
                        }
                    }
                    relay::UrgentOutcome::Limited(wait) => {
                        eprintln!("紧急代查冷却中，还需等 {wait}s | {:.1}s", secs());
                    }
                    relay::UrgentOutcome::Failed => {
                        eprintln!("紧急代查没拿到结果 | {:.1}s", secs());
                    }
                }
                dirty = true;
            }
            Err(tokio::sync::oneshot::error::TryRecvError::Closed) if !urgent_saved_err.is_empty() => {
                restore_urgent(&mut players, &mut urgent_saved_err);
                dirty = true;
            }
            _ => {}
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
                players[i].apply(update);
                round |= stats;
            }
            rescore |= stats;
            dirty = true;
        }
        if rescore {
            let view = render(&players, &win);
            win = predict(&view);
            seats = seats_of(&view);
            // the live estimate starts from the same numbers; the lines already given stay as they were
            if let Some(feed) = &mut feed {
                feed.update(&for_models(&view));
            }
            eprintln!("新战绩到货 | 还缺 {} 人，赛前 {win:?}，{:.1}s", failed(&players), secs());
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
        // a round's stats, the refresh, or everything asked for, have landed: the cache, and the log's first line as the battle now stands
        let complete = fetching && players.iter().all(|p| p.pending.is_empty());
        let refreshed = was_refreshing && refreshing == 0;
        if complete || refreshed || ships_found || round && waits(&players, "stats") == 0 {
            keep(&mut cache, &players, &aged, complete || !fetching);
            send_up(relay, &mut ticket, &mut late, &sink).await;
            match write_log(&log_file, &battle, &seats, &[state.lock().unwrap().live.as_slice(), tail.as_slice()].concat()) {
                Ok(file) => log = file,
                Err(e) => eprintln!("留底没更新: {e:#}"),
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
        match feed.as_mut().map(LiveFeed::poll) {
            Some(Ok(Poll::Line(line))) => {
                let frame = serde_json::from_value(line["live"].clone()).ok();
                let line = line.to_string();
                writeln!(log, "{line}")?;
                let mut state = state.lock().unwrap();
                state.live.push(line);
                state.frames.extend(frame);
            }
            Some(Ok(Poll::Ended)) => {
                close(feed.take(), &mut log, &mut tail)?;
            }
            Some(Err(e)) => {
                eprintln!("实况中断: {e:#}");
                feed = None;
            }
            // A renamed replay can stay open at EOF forever without being truncated.
            Some(Ok(Poll::Idle)) | None if next_battle() => {
                close(feed.take(), &mut log, &mut tail)?;
                if !urgent_saved_err.is_empty() {
                    restore_urgent(&mut players, &mut urgent_saved_err);
                    let mut view = render(&players, &win);
                    view.pending.retain(|what| what != "stats");
                    battle = publish(&view)?;
                    write_log(&log_file, &battle, &seats, &[state.lock().unwrap().live.as_slice(), tail.as_slice()].concat())?;
                }
                if fetching || refreshing > 0 {
                    keep(&mut cache, &players, &aged, !fetching); // what had landed by now
                    write_log(&log_file, &battle, &seats, &[state.lock().unwrap().live.as_slice(), tail.as_slice()].concat())?;
                }
                send_up(relay, &mut ticket, &mut late, &sink).await;
                return Ok(());
            }
            Some(Ok(Poll::Idle)) => {}
            None if !fetching && refreshing == 0 && failed(&players) == 0 => {
                send_up(relay, &mut ticket, &mut late, &sink).await;
                return Ok(());
            }
            None => settle.poll(),
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// The battle's feed is over: its closing stake goes into the log after the last frame, and is kept for the log's
/// rewrites (`tail`), not with the frames the windows are shown.
fn close(feed: Option<LiveFeed>, log: &mut std::fs::File, tail: &mut Option<String>) -> Result<()> {
    if let Some(line) = feed.and_then(|mut f| f.close()) {
        writeln!(log, "{line}")?;
        *tail = Some(line);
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
pub(crate) fn forecast(plan_a: Option<plan_a::Mode>, view: &battle::BattleView, map: &str, session: &seat::Session, personal: Option<&Path>) -> win::WinProbability {
    if win::clan(view) {
        return win::WinProbability::default();
    }
    let mut win = win::predict(view, map);
    win.margin = win.margin.filter(|p| p.is_finite());
    if let Some(mode) = plan_a {
        let me = view.allies.players.iter().find(|p| p.is_self).and_then(|p| p.account_id.as_deref()?.parse::<i64>().ok()).filter(|a| *a > 0);
        let adapters = personal.zip(me).map(|(data, me)| plan_a::personal::load(&plan_a::personal::file(data, me), mode.hyper()));
        if let Some(p) = plan_a::forecast(mode, view, session, adapters) {
            win.margin = p.is_finite().then_some(p);
        }
    }
    win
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

/// How long a China server battle waits for the roster in temp.wowsreplay: its vortex finds nobody by name.
const CN_ROSTER_WAIT: Duration = Duration::from_secs(20);

/// Account ids by name from the roster the game has written to this battle's temp.wowsreplay. On the China server it is
/// waited for until everyone is in it (`CN_ROSTER_WAIT` at most); elsewhere what is there is taken, the rest are searched
/// for by name.
async fn roster_ids(arena: &arena::Arena, data: &Path, file: &Path, region: game::Region) -> HashMap<String, i64> {
    let version = arena.client_version_from_xml.as_deref().unwrap_or_default();
    let humans = arena.vehicles.iter().filter(|v| !v.name.starts_with(':')).count();
    let until = Instant::now() + if region == game::Region::Cn { CN_ROSTER_WAIT } else { Duration::ZERO };
    loop {
        let mut stream = std::fs::read(game::live_replay(file)).ok().filter(|b| !b.is_empty());
        if let Some(b) = stream.as_mut().filter(|_| live::lesta::is_client(version)) {
            live::lesta::renumber_all(b);
        }
        let ids = stream.and_then(|b| Some(live::replay::accounts(live::Defs::load(&models_dir(data).join("defs"), version).ok()?, &b))).unwrap_or_default();
        if ids.len() >= humans || Instant::now() >= until {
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
        if let Ok(Some(a)) = tokio::time::timeout(Duration::from_secs(3), r.lookup(region, Vec::new(), Vec::new(), ids)).await {
            for h in a.ladders.into_iter().filter(|h| h.fresh(relay::LADDER_FRESH)) {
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
    let got = std::mem::take(&mut *sink.lock().unwrap());
    let Some(t) = ticket.clone() else { return };
    let r = r.clone();
    tokio::spawn(async move { r.upload(&t, got.stats, got.clans).await });
}

/// The battle record /history reads and the `seats` the models were given (JSON of `seat::plan_view`; `history::seats`
/// reads them), then every live line so far. Returns the file, open for the lines to come.
/// Written beside the target and swapped in, so a reader never sees half a file.
pub(crate) fn write_log(path: &Path, battle: &str, seats: &str, live: &[String]) -> Result<std::fs::File> {
    let tmp = path.with_extension("tmp");
    let mut text = format!("{{\"battle\":{battle},\"seats\":{seats}}}\n");
    for line in live {
        text.push_str(line);
        text.push('\n');
    }
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)?;
    Ok(std::fs::OpenOptions::new().append(true).open(path)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use radar_core::history::Settler;
    use std::collections::HashMap;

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
            let battle = one_battle(&file, arena::read_arena(&file).unwrap(), region, &data, opts, false, None, None, &[], &state, &data, &mut settle, || true);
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
        let mut log = write_log(&path, "{\"win\":1}", "null", &[]).unwrap();
        writeln!(log, "{{\"clock\":1}}").unwrap();
        log = write_log(&path, "{\"win\":2}", "null", &["{\"clock\":1}".into()]).unwrap();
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
                                    "3248404240": {"battles": 100, "wins": 65, "damage": 7_000_000, "frags": 120, "survived": 45}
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
}
