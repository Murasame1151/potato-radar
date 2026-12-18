//! the log a battle watched live has. The rows of recent.jsonl come first and at once (the sync `serve` starts with);
//! then, in the background, each battle's players are looked up slowly, its replay is run through the live pipeline
//! on a worker thread, and the log is settled and moved into live-log.
use crate::feed::{LiveFeed, Plans, Poll};
use crate::one_battle::{forecast, full_inputs, write_log};
use crate::serve::{local_now, Recent, Served};
use anyhow::{Context, Result};
use radar_core::history::{self, Settler};
use radar_core::live::{self, model::Blame, replay};
use radar_core::plan_a::{seat, Mode};
use radar_core::recent::store::{self, Progress};
use radar_core::recent::{log, Log};
use radar_core::{arena, battle, cache, expected, fetch, game, relay, ships};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedReceiver;

/// How far back a click on 「导入录像」 reaches (the user, 2026-12-13: "导入最近一个月的").
const DAYS: i64 = 30;
/// The full mode's clans and deep stats: asked for at once and once more, not four times as a battle being played does.
const FULL_TRIES: [Duration; 2] = [Duration::ZERO, Duration::from_secs(3)];

/// What every battle of an import is worked out with: `serve`'s own settings.
pub(crate) struct Cfg {
    pub(crate) data: PathBuf,
    pub(crate) models: PathBuf,
    pub(crate) region: game::Region,
    pub(crate) opts: fetch::Options,
    pub(crate) personal: bool,
    /// Where finished replays are: the game's folder and the model archive.
    pub(crate) replays: Vec<PathBuf>,
    pub(crate) plans: Option<Plans>,
    pub(crate) blame: Option<Blame>,
}

/// How far the import is, for /recent.
#[derive(Default)]
pub(crate) struct Status {
    /// 0 = none running, 1 = the replays are being read into rows, 2 = the logs are being filled.
    phase: AtomicU8,
    done: AtomicUsize,
    total: AtomicUsize,
    /// The battles of this run without a log yet.
    waiting: Mutex<Vec<String>>,
    /// How the last run ended: filled, skipped, left for later. A click that finds nothing to do says so here, else
    /// the row in 设置 looked as if the click had not landed (a user's serve.log, 2026-12-16).
    last: Mutex<Option<[usize; 3]>>,
}

impl Status {
    /// `import` of /recent: null when none is running. While the replays are read the counts are the sync's.
    pub(crate) fn json(&self, sync: &Progress) -> Value {
        let n = Ordering::Relaxed;
        match self.phase.load(n) {
            1 => json!({ "phase": "parse", "done": sync.done.load(n), "total": sync.total.load(n), "waiting": [] }),
            2 => json!({ "phase": "fill", "done": self.done.load(n), "total": self.total.load(n), "waiting": *self.waiting.lock().unwrap() }),
            _ => Value::Null,
        }
    }

    /// `import_last` of /recent: `{filled, skipped, left}` of the last run since the start, else null.
    pub(crate) fn last_json(&self) -> Value {
        self.last.lock().unwrap().map_or(Value::Null, |[filled, skipped, left]| json!({ "filled": filled, "skipped": skipped, "left": left }))
    }

    /// A click, before `run` gets to it: the /recent the window asks for right after already says that one is running.
    pub(crate) fn begin(&self) {
        let _ = self.phase.compare_exchange(0, 1, Ordering::Relaxed, Ordering::Relaxed);
    }

    fn finished(&self, id: &str) {
        self.waiting.lock().unwrap().retain(|w| w != id);
        self.done.fetch_add(1, Ordering::Relaxed);
    }
}

/// One battle whose players are known, for a worker thread.
pub(crate) struct Job {
    pub(crate) id: String,
    pub(crate) file: PathBuf,
    pub(crate) region: game::Region,
    pub(crate) players: Vec<fetch::RawPlayer>,
    /// The full mode's inputs and how many pieces of them are missing (`PlanFeed::full`).
    pub(crate) full: Option<(seat::FullInputs, usize)>,
    /// "3 人没查到（why）" when lookups failed for a reason that may pass.
    pub(crate) missed: Option<String>,
}

impl Job {
    /// The job if everyone was looked up: an import, the learning and a check leave the battle for later otherwise.
    fn complete(self) -> Option<Self> {
        self.missed.is_none().then_some(self)
    }
}

/// Infers the region of one replay from its owner's account id; falls back to `fallback` and logs if absent.
pub(crate) fn replay_region(file: &Path, fallback: game::Region, id: &str) -> game::Region {
    // the China server's ids are not in WG's ranges: a China client's replays stay China
    if fallback == game::Region::Cn {
        return fallback;
    }
    match replay::owner_account(file).and_then(game::Region::from_account) {
        Some(r) => r,
        None => {
            eprintln!("{id}: 录像头里没有账号编号，沿用区服 {:?}", fallback);
            fallback
        }
    }
}

/// (arena JSON, packet stream) of a finished replay: `replay::read`, or a test's.
pub(crate) type Read = dyn Fn(&Path) -> Result<(Value, Vec<u8>)> + Send + Sync;
/// Writes a job's log into live-log, using the folder given for the unfinished file, and returns what the log adds to
/// the battle's row: `fill`, or a test's.
pub(crate) type Fill = dyn Fn(&Cfg, &Path, Job) -> Result<Log> + Send + Sync;

/// The file that says an import was begun and from when its battles are (civil seconds, as
/// `history::parse_battle_time` counts them). It stays until every battle has its log, so an import cut short by
/// closing the program carries on at the next start.
fn marker(data: &Path) -> PathBuf {
    data.join("import.json")
}

/// Runs for as long as `serve` does: an import the marker says was cut short at once, then one per click (`kicked`).
/// After each import `learner` looks again: the battles it filled now have logs the personal correction learns from.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run(cfg: Arc<Cfg>, recent: Arc<Recent>, state: Arc<Mutex<Served>>, status: Arc<Status>, mut kicked: UnboundedReceiver<()>, read: Arc<Read>, fill: Arc<Fill>, learner: Option<crate::learn::Learner>) {
    let marker = marker(&cfg.data);
    let mut resume = marker.exists();
    loop {
        if !resume {
            if kicked.recv().await.is_none() {
                return;
            }
            // one that left battles for later keeps its start: a click then goes on with the same month
            if !marker.exists() {
                let now = history::parse_battle_time(&local_now().replace(['-', ':'], "").replace('T', "_")).unwrap_or_default();
                if let Err(e) = std::fs::write(&marker, json!({ "since": now - DAYS * 86_400 }).to_string()) {
                    eprintln!("导入录像没开始: {e}");
                    status.phase.store(0, Ordering::Relaxed);
                    continue;
                }
            }
        }
        resume = false;
        let since = std::fs::read(&marker).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).and_then(|v| v["since"].as_i64()).unwrap_or_default();
        match once(&cfg, &recent, &state, &status, since, &read, &fill).await {
            // every battle has its log, or never will: the next click starts a new month
            Ok(0) => drop(std::fs::remove_file(&marker)),
            Ok(left) => eprintln!("导入录像：{left} 局的战绩没查到，下次启动或再点一次接着补"),
            Err(e) => eprintln!("导入录像中断: {e:#}"),
        }
        if let Some(l) = &learner {
            l.kick();
        }
        status.phase.store(0, Ordering::Relaxed);
        while kicked.try_recv().is_ok() {} // clicks during the run asked for what it was doing
    }
}

/// One import of the random battles since `since`. Returns how many it left for the next (their lookups failed for a
/// reason that may pass).
async fn once(cfg: &Arc<Cfg>, recent: &Arc<Recent>, state: &Mutex<Served>, status: &Arc<Status>, since: i64, read: &Arc<Read>, fill: &Arc<Fill>) -> Result<usize> {
    let started = Instant::now();
    let logs = cfg.data.join("live-log");
    // the rows first: the sync the server starts with, or one more for the replays written since
    status.phase.store(1, Ordering::Relaxed);
    {
        let (recent, replays, logs) = (recent.clone(), cfg.replays.clone(), logs.clone());
        tokio::task::spawn_blocking(move || recent.sync_now(&replays, &logs)).await?;
    }
    let mut files = Vec::new();
    for dir in &cfg.replays {
        store::replays(dir, &mut files);
    }
    let files: HashMap<String, PathBuf> = files.into_iter().filter_map(|f| Some((store::replay_id(f.file_name()?.to_str()?)?.to_string(), f))).collect();
    let mut todo: Vec<(String, PathBuf)> = recent
        .rows()
        .iter()
        .filter(|r| matches!(r.mode.as_str(), "pvp" | "ranked") && history::parse_battle_time(&r.id).is_some_and(|t| t >= since) && !["jsonl", "pack"].iter().any(|x| logs.join(format!("{}.{x}", r.id)).exists()))
        .filter_map(|r| Some((r.id.clone(), files.get(&r.id)?.clone())))
        .collect();
    // oldest first: a battle's seats read the battles of the 90 minutes before it from their logs
    todo.sort();
    *status.waiting.lock().unwrap() = todo.iter().map(|(id, _)| id.clone()).collect();
    status.done.store(0, Ordering::Relaxed);
    status.total.store(todo.len(), Ordering::Relaxed);
    status.phase.store(2, Ordering::Relaxed);
    eprintln!("导入录像：读录像 {:.1}s，{} 局待补", started.elapsed().as_secs_f64(), todo.len());
    if todo.is_empty() {
        *status.last.lock().unwrap() = Some([0, 0, 0]);
        return Ok(0);
    }

    // the replays run on threads of their own, several at once (the user, 2026-12-13: "重放录像这种事情能不能并行加速"),
    // at most half the cores and below normal priority: the game may be running
    let workers = std::thread::available_parallelism().map_or(1, |n| n.get() / 2).clamp(1, 4);
    let (jobs, taken) = std::sync::mpsc::channel::<Job>();
    let taken = Arc::new(Mutex::new(taken));
    let (report, mut reports) = tokio::sync::mpsc::unbounded_channel::<(String, Result<Log>)>();
    let stage = cfg.data.join("import-tmp");
    let _ = std::fs::remove_dir_all(&stage); // what a run that was cut short left
    for n in 0..workers {
        let (cfg, fill, taken, report, stage) = (cfg.clone(), fill.clone(), taken.clone(), report.clone(), stage.join(n.to_string()));
        std::thread::spawn(move || {
            // SAFETY: changes the priority of the calling thread only
            unsafe { windows_sys::Win32::System::Threading::SetThreadPriority(windows_sys::Win32::System::Threading::GetCurrentThread(), windows_sys::Win32::System::Threading::THREAD_PRIORITY_BELOW_NORMAL) };
            loop {
                // the lock is held while waiting for a job, not while working on it
                let Ok(job) = taken.lock().unwrap_or_else(|e| e.into_inner()).recv() else { return };
                let (id, began) = (job.id.clone(), Instant::now());
                let done = fill(&cfg, &stage, job);
                eprintln!("{id}: 导入重放 {:.1}s", began.elapsed().as_secs_f64());
                if report.send((id, done)).is_err() {
                    return;
                }
            }
        });
    }
    drop(report);

    let clients = fetch::Clients::slow()?;
    let (mut filled, mut skipped, mut left) = (0, 0, Vec::new());
    let mut finish = |id: String, done: Result<Log>| {
        match done {
            Ok(log) => {
                filled += 1;
                recent.relog(&id, log);
                // the result goes into history-results.json now: the battles after this one read it for their seats
                history::list(&logs, &cfg.replays, &cfg.data.join("history-results.json"));
            }
            Err(e) => {
                skipped += 1;
                eprintln!("{id}: 导入跳过，{e:#}");
            }
        }
        status.finished(&id);
    };
    // a battle whose lookups failed for a passing reason is tried once more after the others
    for round in 0..2 {
        for (id, file) in std::mem::take(if round == 0 { &mut todo } else { &mut left }) {
            while let Ok((id, done)) = reports.try_recv() {
                finish(id, done);
            }
            // a battle being played goes first: its lookups, and what it writes into the player cache
            while state.lock().unwrap().fetching {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            match prepare(cfg, &clients, &id, &file, read, true, None).await.map(Job::complete) {
                Ok(Some(job)) => drop(jobs.send(job)),
                Ok(None) => left.push((id, file)),
                Err(e) => finish(id, Err(e)),
            }
        }
    }
    drop(jobs);
    while let Some((id, done)) = reports.recv().await {
        finish(id, done);
    }
    let _ = std::fs::remove_dir_all(&stage);
    for (id, _) in &left {
        status.finished(id);
    }
    eprintln!("导入录像完成：补了 {filled} 局，跳过 {skipped} 局，{} 局没查到战绩，{:.0}s", left.len(), started.elapsed().as_secs_f64());
    *status.last.lock().unwrap() = Some([filled, skipped, left.len()]);
    Ok(left.len())
}

/// The players of one battle, looked up through the slow clients and kept in the player cache; who was looked up in
/// the last 7 days comes from there. Who failed for a reason that may pass is in `Job::missed`. An error when the battle
/// cannot be filled at all (no definitions for its client version): nobody is asked.
async fn prepare(cfg: &Cfg, clients: &fetch::Clients, id: &str, file: &Path, read: &Arc<Read>, only_random: bool, relay: Option<&relay::Relay>) -> Result<Job> {
    // one battle at a time, whoever asks (an import, the lookups for the personal correction, 录像回放): each reads
    // the player cache, adds to it and writes it back, and together they stay at the slow clients' pace
    static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _one = ONE.lock().await;
    let began = Instant::now();
    let (read, path) = (read.clone(), file.to_path_buf());
    let (arena, stream) = tokio::task::spawn_blocking(move || read(&path)).await??;
    if ships::Catalog::load(Some(cfg.data.join("ships-extra.json"))).plays_test_ship(&arena) {
        anyhow::bail!("本人开的是测试船，不读");
    }
    let arena = arena::parse_arena_bytes(&serde_json::to_vec(&arena)?)?;
    if only_random && !arena.recorded() {
        anyhow::bail!("不是纯真人随机战或排位");
    }
    let defs = live::Defs::load(&cfg.models.join("defs"), arena.client_version_from_xml.as_deref().context("录像里没有客户端版本")?)?;
    let opts = cfg.opts.of(&arena);
    let region = replay_region(file, cfg.region, id);
    let names: Vec<String> = arena.vehicles.iter().map(|v| v.name.clone()).collect();
    // read again for every battle: a battle played meanwhile has written to it
    let file_of = cfg.data.join("players.json");
    let mut cache = tokio::task::spawn_blocking(move || cache::PlayerCache::load(Some(file_of))).await?;
    let mut plan = cache.plan(region, &names, opts, cache::KEEP_SECS);
    // everyone by the id in the replay's roster: no name search (none at all on the China server)
    plan.know(&live::replay::accounts(defs, &stream));
    let mut players = plan.players.clone();
    // the shared cache first, as a battle asks it (录像回放 only; user, 2026-12-18: a player in China got 23 of 24 timed
    // out replaying what a battle had looked up fast): its up-to-date rows are not fetched
    let mut fetch_plan = plan.clone();
    if let Some(answer) = match relay {
        Some(r) => r.lookup(region, relay::ids(&plan.players).into_iter().map(|(_, id)| id).collect(), Vec::new(), Vec::new()).await,
        None => None,
    } {
        let fresh = relay::round(&answer, &plan.players, opts).fresh;
        eprintln!("{id}: 共享缓存给了 {} 人", fresh.len());
        for (i, row, _) in fresh {
            fetch_plan.need_stats[i] = false;
            players[i].apply(fetch::Update::Stats(row));
        }
    }
    let asked = fetch_plan.need_stats.iter().filter(|n| **n).count();
    let before = clients.vortex.started();
    fetch::fetch_progressive(clients, region, &fetch_plan, opts, |i, update| players[i].apply(update)).await;
    let mut full = None;
    if opts.mode == Mode::Full {
        if let Some(got) = full_inputs(clients, region, &players, opts, cfg.data.join("clans.json"), &FULL_TRIES, None).await {
            for (i, update) in got.filled {
                players[i].apply(update);
            }
            full = Some((got.inputs, got.missing));
        }
    }
    cache.store(region, &plan, &players, opts, true);
    if let Err(e) = cache.save() {
        eprintln!("玩家缓存保存失败: {e:#}");
    }
    let (requests, secs) = (clients.vortex.started() - before, began.elapsed().as_secs_f64());
    if requests > 0 {
        eprintln!("{id}: 导入查了 {asked} 人（{:?}），{requests} 个请求，{secs:.1}s，每秒 {:.2} 个", region, requests as f64 / secs);
    }
    let failed: Vec<_> = players.iter().filter(|p| p.status == fetch::Status::Unavailable && p.transient).collect();
    let missed = failed.first().map(|p| format!("{} 人没查到（{}）", failed.len(), p.error.as_deref().unwrap_or("原因不明")));
    if let Some(m) = &missed {
        eprintln!("{id}: {m}");
    }
    Ok(Job { id: id.into(), file: file.into(), region, players, full, missed })
}

/// The battle `id` made again from its replay, as a pack, for the server's check (`upload::send_again`; user, 2026-12-17:
/// "改成再让客户端生成一次pack来复验"): run through as an import would, in `again-tmp` beside the data, which is emptied
/// after. None when the replay is gone or will not run.
pub(crate) async fn again(cfg: &Arc<Cfg>, id: &str) -> Option<Vec<u8>> {
    let made = async {
        let file = radar_core::upload::find_replay(&cfg.replays, id).context("录像已经不在了")?;
        let read: Arc<Read> = Arc::new(|f: &Path| replay::read(f));
        let job = prepare(cfg, &fetch::Clients::slow()?, id, &file, &read, false, None).await?.complete().context("有人的战绩没查到")?;
        let (cfg, stage) = (cfg.clone(), cfg.data.join("again-tmp"));
        tokio::task::spawn_blocking(move || -> Result<Vec<u8>> {
            let (staged, _) = run_through(&cfg, &stage, job)?;
            let packed = radar_core::log_pack::pack(&std::fs::read(&staged)?);
            let _ = std::fs::remove_dir_all(&stage);
            packed
        })
        .await?
    };
    made.await.map_err(|e: anyhow::Error| eprintln!("{id}: 复验没能重新生成: {e:#}")).ok()
}

/// For the personal correction (the user, 2026-12-17: "没有数据就主动去拉，有缓存就用缓存"): the random battles of the
/// last `DAYS` days that have a replay in `cfg.replays` and no seats (played without this program, or logged before
/// 2026-12-17) get their players looked up as an import's are, who is in the player cache from there and the rest
/// slowly, and the seats kept (`seat::keep`); `learner` then takes them. No log is written: the history stays as it
/// is. Once per start of `serve`; a battle somebody could not be looked up for is left for the next start.
pub(crate) async fn seats_for_learning(cfg: Arc<Cfg>, recent: Arc<Recent>, state: Arc<Mutex<Served>>, status: Arc<Status>, learner: crate::learn::Learner) {
    let logs = cfg.data.join("live-log");
    {
        let (recent, replays, logs) = (recent.clone(), cfg.replays.clone(), logs.clone());
        if tokio::task::spawn_blocking(move || recent.sync_now(&replays, &logs)).await.is_err() {
            return;
        }
    }
    let since = history::parse_battle_time(&local_now().replace(['-', ':'], "").replace('T', "_")).unwrap_or_default() - DAYS * 86_400;
    let mut files = Vec::new();
    for dir in &cfg.replays {
        store::replays(dir, &mut files);
    }
    let files: HashMap<String, PathBuf> = files.into_iter().filter_map(|f| Some((store::replay_id(f.file_name()?.to_str()?)?.to_string(), f))).collect();
    let mut todo: Vec<(String, PathBuf)> = recent
        .rows()
        .iter()
        .filter(|r| r.mode == "pvp" && history::parse_battle_time(&r.id).is_some_and(|t| t >= since) && seat::logged(&cfg.data, &r.id).is_none())
        .filter_map(|r| Some((r.id.clone(), files.get(&r.id)?.clone())))
        .collect();
    // oldest first, as they are learned
    todo.sort();
    todo.dedup();
    if todo.is_empty() {
        return;
    }
    eprintln!("个人修正：最近 {DAYS} 天有 {} 局随机战没有开局战绩，后台慢速去查（缓存里有的人不重查）", todo.len());
    let Ok(clients) = fetch::Clients::slow() else { return };
    let read: Arc<Read> = Arc::new(|f: &Path| replay::read(f));
    let catalog = ships::Catalog::load(Some(cfg.data.join("ships-extra.json")));
    let expected = expected::cached(&cfg.data.join("expected.json")).unwrap_or_default();
    let (started, mut done, mut left, mut failed) = (Instant::now(), 0, 0, 0);
    for (id, file) in todo {
        // a battle being played and an import go first
        while state.lock().unwrap().fetching || status.phase.load(Ordering::Relaxed) != 0 {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        if seat::logged(&cfg.data, &id).is_some() {
            continue; // an import gave it a log meanwhile
        }
        let seats = async {
            let Some(job) = prepare(&cfg, &clients, &id, &file, &read, true, None).await?.complete() else { return Ok(false) };
            let (arena, _) = replay::read(&job.file)?;
            let arena = arena::parse_arena_bytes(&serde_json::to_vec(&arena)?)?;
            let view = battle::build(&arena, job.region, job.players, &catalog, &expected);
            let session = seat::Session::from_history(&logs, &cfg.data.join("history-results.json"), &expected, &view.date_time);
            seat::keep(&cfg.data, &id, &seat::plan_view(&view, &session))?;
            anyhow::Ok(true)
        };
        match seats.await {
            Ok(true) => {
                done += 1;
                // a long round teaches as it goes
                if done % 20 == 0 {
                    learner.kick();
                }
            }
            Ok(false) => left += 1,
            Err(e) => {
                failed += 1;
                eprintln!("{id}: 个人修正查不了这一局的开局战绩，{e:#}");
            }
        }
    }
    eprintln!("个人修正：查到 {done} 局的开局战绩，{left} 局有人没查到（下次启动再查），{failed} 局查不了，{:.0}s", started.elapsed().as_secs_f64());
    learner.kick();
}

/// One battle's log (`run_through`), written in `stage` and moved into live-log whole, so nothing ever reads half of it.
pub(crate) fn fill(cfg: &Cfg, stage: &Path, job: Job) -> Result<Log> {
    let id = job.id.clone();
    let (staged, account) = run_through(cfg, stage, job)?;
    let path = cfg.data.join("live-log").join(format!("{id}.jsonl"));
    std::fs::rename(&staged, &path)?;
    Ok(log::facts(&path, account))
}

/// 录像回放 (实验): where the log of one replay is, as {"dir", "id"}, or {"error"}. A battle with a log in the history is
/// shown from that log; any other is run through the live pipeline as an import would, into `replay-view` beside
/// live-log, which the next one empties: it never goes into the history or the stats.
pub(crate) fn view(cfg: Option<&Arc<Cfg>>, relay: Option<&relay::Relay>, file: &Path) -> String {
    let answer = || -> Result<Value> {
        let cfg = cfg.context("后台还没准备好，稍等再试")?;
        let name = file.file_name().and_then(|n| n.to_str()).filter(|_| replay::is_replay(file)).context("不是对局录像")?;
        let (arena, stream) = replay::read(file)?;
        // a renamed replay: the id is the battle's own time, and the settler finds it by that prefix, so it gets a copy named so
        let (id, file) = match store::replay_id(name) {
            Some(id) => (id.to_string(), file.to_path_buf()),
            None => {
                let id = crate::serve::replay_stamp(arena["dateTime"].as_str().context("录像里没有对局时间")?);
                let dir = cfg.data.join("replay-view-src");
                let _ = std::fs::remove_dir_all(&dir);
                std::fs::create_dir_all(&dir)?;
                let copy = dir.join(format!("{id}_{name}"));
                std::fs::copy(file, &copy)?;
                (id, copy)
            }
        };
        let logs = cfg.data.join("live-log");
        if history::read_log(&logs, &id).is_some() {
            return Ok(json!({ "dir": logs, "id": id }));
        }
        replay::results(&stream).context("录像里没有结算：对局没打完")?;
        let read: Arc<Read> = Arc::new(|f: &Path| replay::read(f));
        let file = file.as_path();
        // one battle's lookups, as a battle being played makes them: the slow clients are for imports of dozens (user,
        // 2026-12-18: a replay of 24 unknown Lesta players took 35 s with them; "怎么这么慢")
        let clients = fetch::Clients::new()?;
        // multi-threaded: the full mode's lookups use block_in_place
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
        // shown with whoever was found: a replay view goes nowhere, and a later one looks the rest up again
        let job = runtime.block_on(prepare(cfg, &clients, &id, file, &read, false, relay))?;
        let missed = job.missed.clone();
        let stage = cfg.data.join("replay-view");
        run_through(cfg, &stage, job)?;
        Ok(json!({ "dir": stage, "id": id, "missed": missed }))
    };
    answer().unwrap_or_else(|e| json!({ "error": format!("{e:#}") })).to_string()
}

/// One battle's log as `serve` would have written it: the battle with its pre-battle chances (marked `imported`),
/// every live line of the replay's stream, and the settled frame, in `stage`. Returns the file and whose replay it is.
fn run_through(cfg: &Cfg, stage: &Path, job: Job) -> Result<(PathBuf, i64)> {
    let (arena, stream) = replay::read(&job.file)?;
    let account = replay::results(&stream).context("录像里没有结算")?["accountDBID"].as_i64().context("结算里没有本人")?;
    let arena = arena::parse_arena_bytes(&serde_json::to_vec(&arena)?)?;
    // the tables as they are on disk: the program keeps them up to date at every start
    let (catalog, expected_file) = (ships::Catalog::load(Some(cfg.data.join("ships-extra.json"))), cfg.data.join("expected.json"));
    let expected = expected::cached(&expected_file).unwrap_or_default();
    let mut view = battle::build(&arena, job.region, job.players, &catalog, &expected);
    let logs = cfg.data.join("live-log");
    let session = seat::Session::from_history(&logs, &cfg.data.join("history-results.json"), &expected, &view.date_time);
    let personal = cfg.personal.then_some(cfg.data.as_path());
    view.win = forecast(cfg.plans.map(|p| p.mode), &view, crate::map_id(&arena), &session, personal);
    let mut battle = serde_json::to_value(&view)?;
    battle["imported"] = json!(true);
    let seats = serde_json::to_string(&seat::plan_view(&view, &session))?;
    let plan = cfg.plans.map(|p| (p, session, personal.map(Path::to_path_buf)));
    let mut feed = LiveFeed::open(&arena, &view, &cfg.models, None, &expected_file, plan)?;
    if let Some((inputs, missing)) = job.full {
        feed.full(inputs, missing);
    }
    let lines = lines(&mut feed, &stream, &job.id);
    // settled where it is the only log, by the settler `serve` has: it looks at the newest logs of a folder
    let _ = std::fs::remove_dir_all(stage);
    std::fs::create_dir_all(stage)?;
    let staged = stage.join(format!("{}.jsonl", job.id));
    drop(write_log(&staged, &battle.to_string(), &seats, &lines)?);
    let replays = job.file.parent().context("录像没有文件夹")?.to_path_buf();
    if Settler::new(stage.into(), replays, cfg.blame).with_due(expected_file).with_defs(cfg.models.join("defs")).poll().is_none() {
        eprintln!("{}: 导入的这一局没有结算帧", job.id);
    }
    Ok((staged, account))
}

/// Every live line of a finished replay's stream, as `one_battle` logs them: one per piece of `pieces`. An error
/// ends them where the live feed would have stopped.
fn lines(feed: &mut LiveFeed, stream: &[u8], id: &str) -> Vec<String> {
    let mut out = Vec::new();
    for piece in pieces(stream) {
        match feed.push(piece) {
            Ok(Poll::Line(line)) => out.push(line.to_string()),
            Ok(_) => {}
            Err(e) => {
                eprintln!("{id}: 实况中断: {e:#}");
                return out;
            }
        }
    }
    out.extend(feed.close());
    out
}

/// A packet stream in the pieces the game might have written it in: each ends with the first packet of a new second
/// of the replay clock, so the feed gives one line per second of battle time.
fn pieces(stream: &[u8]) -> Vec<&[u8]> {
    let (mut pos, mut from, mut due, mut out) = (0, 0, 1.0, Vec::new());
    while let Some(p) = replay::next_packet(stream, &mut pos) {
        if p.time >= due {
            out.push(&stream[from..pos]);
            (from, due) = (pos, p.time.floor() + 1.0);
        }
    }
    if from < stream.len() {
        out.push(&stream[from..]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn packet(time: f32) -> Vec<u8> {
        [&3u32.to_le_bytes()[..], &8u32.to_le_bytes(), &time.to_le_bytes(), b"abc"].concat()
    }

    #[test]
    fn a_stream_is_cut_once_a_second_of_its_clock() {
        let times = [0.0, 0.4, 1.0, 1.2, 1.9, 2.0, 5.5, 5.6, 6.5, 0.0];
        let stream: Vec<u8> = times.iter().flat_map(|t| packet(*t)).collect();
        let cut: Vec<usize> = pieces(&stream).iter().map(|p| p.len() / 15).collect();
        // ends at 1.0, 2.0, 5.5 and 6.5; the closing packet (time 0) is the rest
        assert_eq!(cut, [3, 3, 1, 2, 1]);
        assert_eq!(pieces(&stream).concat(), stream);
        // half a packet at the end is handed on too: the feed keeps it for later, as with the growing file
        let cut_short = &stream[..stream.len() - 4];
        assert_eq!(pieces(cut_short).concat(), cut_short);
        assert!(pieces(&[]).is_empty());
    }

    /// A data folder with rows of three battles of today that have a replay (the middle one of a client there are no
    /// definitions for), and three that an import must leave alone: one from last year, one that is not a random
    /// battle, one that has its log.
    fn folder(name: &str) -> (Arc<Cfg>, Arc<Recent>, [String; 3]) {
        let data = std::env::temp_dir().join(format!("potato-radar-import-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        let (logs, replays, defs) = (data.join("live-log"), data.join("replays"), data.join("models").join("defs"));
        for dir in [&logs, &replays, &defs] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(defs.join("15_11_0.json"), r#"{"version":"t","types":[],"entities":[],"hooks":{},"players":{"player":{},"bot":{},"observer":{}}}"#).unwrap();
        let fixture: Value = serde_json::from_str(include_str!("../../radar-core/tests/fixtures/recent_rows.json")).unwrap();
        let today = local_now()[..10].replace('-', "");
        let ids = ["000001", "000002", "000003"].map(|t| format!("{today}_{t}"));
        let mut rows = String::new();
        let mut row = |id: &str, mode: &str| {
            let mut r = fixture["rows"][0].clone();
            (r["id"], r["mode"], r["margin"]) = (json!(id), json!(mode), Value::Null);
            rows += &format!("{r}\n");
            std::fs::write(replays.join(format!("{id}_x.wowsreplay")), "").unwrap();
        };
        for id in &ids {
            row(id, "pvp");
        }
        row("20251201_000000", "pvp");
        row(&format!("{today}_000004"), "cooperative");
        row(&format!("{today}_000005"), "pvp");
        std::fs::write(logs.join(format!("{today}_000005.jsonl")), "{\"battle\":{}}\n").unwrap();
        // a log packed once its battle was over counts as one too
        row(&format!("{today}_000006"), "pvp");
        std::fs::write(logs.join(format!("{today}_000006.pack")), "").unwrap();
        std::fs::write(data.join("recent.jsonl"), rows).unwrap();
        let mut players = cache::PlayerCache::load(Some(data.join("players.json")));
        let names = ["Player_01".to_string()];
        let plan = players.plan(game::Region::Asia, &names, fetch::Options::default(), cache::KEEP_SECS);
        let p = fetch::RawPlayer { account_id: Some("1".into()), status: fetch::Status::Ready, ..fetch::RawPlayer::new("Player_01") };
        players.store(game::Region::Asia, &plan, &[p], fetch::Options::default(), true);
        players.save().unwrap();
        let recent = Arc::new(Recent::open(store::Store::open(data.join("recent.jsonl"))));
        let cfg = Cfg { models: data.join("models"), region: game::Region::Asia, opts: fetch::Options::default(), personal: false, replays: vec![replays], plans: None, blame: None, data };
        (Arc::new(cfg), recent, ids)
    }

    /// The arena of a fake replay: cached human player, so nobody is looked up; the battle `old` is of client 14.9.
    fn read(old: String) -> Arc<Read> {
        Arc::new(move |file: &Path| {
            let version = if file.to_string_lossy().contains(&old) { "14,9,0,1" } else { "15,11,0,1" };
            Ok((json!({ "vehicles": [{ "id": 1, "name": "Player_01", "relation": 0, "shipId": 4279154384u64 }], "matchGroup": "pvp", "playersPerTeam": 12, "clientVersionFromXml": version }), Vec::new()))
        })
    }

    /// A fill that writes a one-line log and says which battles it was given; after `free` of them it never returns,
    /// as when the program is closed in the middle of a replay.
    fn filler(free: usize, seen: Arc<Mutex<Vec<String>>>) -> Arc<Fill> {
        Arc::new(move |cfg: &Cfg, _: &Path, job: Job| {
            let n = {
                let mut seen = seen.lock().unwrap();
                seen.push(job.id.clone());
                seen.len()
            };
            if n > free {
                loop {
                    std::thread::park();
                }
            }
            let path = cfg.data.join("live-log").join(format!("{}.jsonl", job.id));
            writeln!(std::fs::File::create(&path)?, "{{\"battle\":{{\"win\":{{\"margin\":0.6}},\"imported\":true}}}}")?;
            Ok(log::facts(&path, 1))
        })
    }

    async fn until(what: impl Fn() -> bool) {
        for _ in 0..500 {
            if what() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the import did not get there in 10 s");
    }

    #[tokio::test]
    async fn an_import_cut_short_carries_on_and_skips_what_it_cannot_decode() {
        let (cfg, recent, ids) = folder("resume");
        let (state, marker) = (Arc::new(Mutex::new(Served::default())), marker(&cfg.data));
        let start = |free: usize| {
            let (seen, status) = (Arc::new(Mutex::new(Vec::new())), Arc::new(Status::default()));
            let (kick, kicked) = tokio::sync::mpsc::unbounded_channel();
            let task = tokio::spawn(run(cfg.clone(), recent.clone(), state.clone(), status.clone(), kicked, read(ids[1].clone()), filler(free, seen.clone()), None));
            (kick, task, seen, status)
        };
        let margins = || recent.rows().iter().filter(|r| r.log.margin == Some(0.6)).map(|r| r.id.clone()).collect::<Vec<_>>();

        // nothing happens before the click; then the first battle is filled, the second cannot be, the third hangs
        let (kick, task, seen, status) = start(1);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!marker.exists() && status.json(&Progress::default()).is_null());
        kick.send(()).unwrap();
        until(|| status.done.load(Ordering::Relaxed) == 2 && seen.lock().unwrap().len() == 2).await;
        let shown = status.json(&Progress::default());
        assert_eq!((&shown["phase"], &shown["done"], &shown["total"], &shown["waiting"]), (&json!("fill"), &json!(2), &json!(3), &json!([ids[2]])));
        assert_eq!((margins(), seen.lock().unwrap().clone()), (vec![ids[0].clone()], vec![ids[0].clone(), ids[2].clone()]));
        // the program is closed: the marker stays
        task.abort();
        assert!(marker.exists());

        // the next start goes on without a click, with the battles that still have no log; the one of client 14.9 is
        // looked at again and skipped again, and once all are through the marker goes
        let (_kick, task, seen, status) = start(usize::MAX);
        until(|| !marker.exists()).await;
        assert_eq!(*seen.lock().unwrap(), [ids[2].clone()]);
        assert_eq!(margins(), [ids[0].clone(), ids[2].clone()]);
        until(|| status.json(&Progress::default()).is_null()).await;
        task.abort();
        // what the rows gained is on disk
        let kept = Recent::open(store::Store::open(cfg.data.join("recent.jsonl")));
        assert_eq!(kept.rows().iter().filter(|r| r.log.margin == Some(0.6)).count(), 2);
        assert!(!cfg.data.join("import-tmp").exists());
        std::fs::remove_dir_all(&cfg.data).unwrap();
    }

    #[tokio::test]
    async fn training_room_is_not_imported() {
        let (cfg, recent, ids) = folder("training");
        let (state, marker, status) = (Arc::new(Mutex::new(Served::default())), marker(&cfg.data), Arc::new(Status::default()));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (kick, kicked) = tokio::sync::mpsc::unbounded_channel();
        let room_id = ids[1].clone();
        let read: Arc<Read> = Arc::new(move |file: &Path| {
            let per_team = if file.to_string_lossy().contains(&room_id) { 1 } else { 12 };
            let map = if per_team == 1 { "spaces/00_CO_ocean" } else { "spaces/46_Estuary" };
            Ok((
                json!({
                    "vehicles": [{ "id": 1, "name": "Player_01", "relation": 0, "shipId": 4279154384u64 }],
                    "matchGroup": "pvp",
                    "playersPerTeam": per_team,
                    "mapName": map,
                    "clientVersionFromXml": "15,11,0,1"
                }),
                Vec::new(),
            ))
        });
        let task = tokio::spawn(run(cfg.clone(), recent.clone(), state, status.clone(), kicked, read, filler(usize::MAX, seen.clone()), None));
        kick.send(()).unwrap();
        until(|| status.done.load(Ordering::Relaxed) == 3 && !marker.exists()).await;
        task.abort();
        assert_eq!(*seen.lock().unwrap(), [ids[0].clone(), ids[2].clone()]);
        assert!(!cfg.data.join("live-log").join(format!("{}.jsonl", ids[1])).exists());
        std::fs::remove_dir_all(&cfg.data).unwrap();
    }

    #[tokio::test]
    async fn ranked_battle_is_imported() {
        let (cfg, _, ids) = folder("ranked");
        // the second battle is a ranked one, in its row and in its replay
        let file = cfg.data.join("recent.jsonl");
        let rows: String = std::fs::read_to_string(&file)
            .unwrap()
            .lines()
            .map(|l| {
                let mut r: Value = serde_json::from_str(l).unwrap();
                if r["id"] == json!(ids[1]) {
                    r["mode"] = json!("ranked");
                }
                format!("{r}\n")
            })
            .collect();
        std::fs::write(&file, rows).unwrap();
        let recent = Arc::new(Recent::open(store::Store::open(file)));
        let (state, marker, status) = (Arc::new(Mutex::new(Served::default())), marker(&cfg.data), Arc::new(Status::default()));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (kick, kicked) = tokio::sync::mpsc::unbounded_channel();
        let ranked_id = ids[1].clone();
        let read: Arc<Read> = Arc::new(move |file: &Path| {
            let (group, per_team) = if file.to_string_lossy().contains(&ranked_id) { ("ranked", 7) } else { ("pvp", 12) };
            Ok((json!({ "vehicles": [{ "id": 1, "name": "Player_01", "relation": 0, "shipId": 4279154384u64 }], "matchGroup": group, "playersPerTeam": per_team, "mapName": "spaces/46_Estuary", "clientVersionFromXml": "15,11,0,1" }), Vec::new()))
        });
        let task = tokio::spawn(run(cfg.clone(), recent, state, status.clone(), kicked, read, filler(usize::MAX, seen.clone()), None));
        kick.send(()).unwrap();
        until(|| status.done.load(Ordering::Relaxed) == 3 && !marker.exists()).await;
        until(|| status.last_json() == json!({ "filled": 3, "skipped": 0, "left": 0 })).await;
        // a second click finds nothing left, and says so
        kick.send(()).unwrap();
        until(|| status.last_json() == json!({ "filled": 0, "skipped": 0, "left": 0 })).await;
        task.abort();
        assert_eq!(*seen.lock().unwrap(), ids);
        std::fs::remove_dir_all(&cfg.data).unwrap();
    }

    #[tokio::test]
    async fn bot_padded_random_battle_is_not_imported() {
        let (cfg, recent, ids) = folder("bot_padded");
        let (state, marker, status) = (Arc::new(Mutex::new(Served::default())), marker(&cfg.data), Arc::new(Status::default()));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (kick, kicked) = tokio::sync::mpsc::unbounded_channel();
        let bot_id = ids[1].clone();
        let read: Arc<Read> = Arc::new(move |file: &Path| {
            let mut vehicles = vec![json!({ "id": 1, "name": "Player_01", "relation": 0, "shipId": 4279154384u64 })];
            if file.to_string_lossy().contains(&bot_id) {
                vehicles.push(json!({ "id": 2, "name": ":Bot_01:", "relation": 2, "shipId": 4279154384u64 }));
            }
            Ok((
                json!({
                    "vehicles": vehicles,
                    "matchGroup": "pvp",
                    "playersPerTeam": 12,
                    "mapName": "spaces/46_Estuary",
                    "clientVersionFromXml": "15,11,0,1"
                }),
                Vec::new(),
            ))
        });
        let task = tokio::spawn(run(cfg.clone(), recent.clone(), state, status.clone(), kicked, read, filler(usize::MAX, seen.clone()), None));
        kick.send(()).unwrap();
        until(|| status.done.load(Ordering::Relaxed) == 3 && !marker.exists()).await;
        task.abort();
        assert_eq!(*seen.lock().unwrap(), [ids[0].clone(), ids[2].clone()]);
        assert!(!cfg.data.join("live-log").join(format!("{}.jsonl", ids[1])).exists());
        std::fs::remove_dir_all(&cfg.data).unwrap();
    }

    #[tokio::test]
    async fn a_client_version_without_definitions_is_refused_before_anyone_is_looked_up() {
        let (cfg, _, ids) = folder("version");
        let clients = fetch::Clients::slow().unwrap();
        let file = cfg.replays[0].join(format!("{}_x.wowsreplay", ids[1]));
        let refused = prepare(&cfg, &clients, &ids[1], &file, &read(ids[1].clone()), true, None).await.map(|_| ()).unwrap_err();
        assert!(format!("{refused:#}").contains("没有客户端版本 14,9,0,1 的实体定义"), "{refused:#}");
        let file = cfg.replays[0].join(format!("{}_x.wowsreplay", ids[0]));
        let taken = prepare(&cfg, &clients, &ids[0], &file, &read(ids[1].clone()), true, None).await;
        assert!(taken.is_ok_and(|j| j.id == ids[0] && j.players.len() == 1 && j.missed.is_none()));
        assert_eq!(clients.vortex.started(), 0);
        std::fs::remove_dir_all(&cfg.data).unwrap();
    }

    #[test]
    fn replay_region_infers_from_header_and_falls_back() {
        let dir = std::env::temp_dir().join(format!("potato-radar-import-region-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let make = |blocks: &[&[u8]]| {
            let mut out = vec![0x12, 0x32, 0x34, 0x11];
            out.extend_from_slice(&(blocks.len() as u32).to_le_bytes());
            for b in blocks {
                out.extend_from_slice(&(b.len() as u32).to_le_bytes());
                out.extend_from_slice(b);
            }
            out
        };
        let (eu, asia, none) = (dir.join("eu.wowsreplay"), dir.join("asia.wowsreplay"), dir.join("none.wowsreplay"));
        std::fs::write(&eu, make(&[b"{}", b"{}", b"676290577.2672910269405981"])).unwrap();
        std::fs::write(&asia, make(&[b"{}", b"{}", b"2031646775.2257840335098075"])).unwrap();
        std::fs::write(&none, make(&[b"{}"])).unwrap();
        assert_eq!(replay_region(&eu, game::Region::Asia, "eu"), game::Region::Eu);
        assert_eq!(replay_region(&asia, game::Region::Eu, "asia"), game::Region::Asia);
        assert_eq!(replay_region(&none, game::Region::Na, "none"), game::Region::Na);
        assert_eq!(replay_region(&asia, game::Region::Cn, "cn"), game::Region::Cn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The same stream through the live path (a file that grows piece by piece, polled after each) and through the
    /// import: the same lines. RADAR_TEST_REPLAY names the replay, else the newest of the game folder that lasted 10
    /// minutes (a short one has too few lines to tell); the models are RADAR_MODELS or the data folder's export.
    /// Nothing is written but a temp file, and nobody is looked up.
    #[test]
    #[ignore = "reads a replay, the models and the player cache of this machine"]
    fn a_replay_gives_the_lines_of_the_live_path() {
        let local = PathBuf::from(std::env::var("LOCALAPPDATA").unwrap()).join("potato-radar");
        let models = crate::models_dir(&local);
        let file = std::env::var_os("RADAR_TEST_REPLAY").map(PathBuf::from).unwrap_or_else(|| {
            let mut files = Vec::new();
            store::replays(Path::new(r"D:\World_of_Warships\replays"), &mut files);
            files.sort_unstable();
            let long = |f: &PathBuf| replay::read(f).ok().and_then(|(_, s)| Some(replay::outcome(&replay::results(&s)?)?.1)).is_some_and(|secs| secs >= 600);
            files.into_iter().rev().find(long).expect("no replay of 10 minutes in the game folder")
        });
        let (arena, stream) = replay::read(&file).unwrap();
        let arena = arena::parse_arena_bytes(&serde_json::to_vec(&arena).unwrap()).unwrap();
        let names: Vec<String> = arena.vehicles.iter().map(|v| v.name.clone()).collect();
        let players = cache::PlayerCache::load(Some(local.join("players.json"))).plan(game::Region::Asia, &names, fetch::Options::default(), u64::MAX).players;
        let expected_file = local.join("expected.json");
        let view = battle::build(&arena, game::Region::Asia, players, &ships::Catalog::load(None), &expected::cached(&expected_file).unwrap_or_default());
        let plan = || Plans::load(Mode::NoApi).ok().map(|p| (p, seat::Session::default(), None));

        let grown = std::env::temp_dir().join(format!("potato-radar-import-live-{}.wowsreplay", std::process::id()));
        let mut out = std::fs::File::create(&grown).unwrap();
        let mut live = LiveFeed::open(&arena, &view, &models, Some(&grown), &expected_file, plan()).unwrap();
        let mut want = Vec::new();
        for piece in pieces(&stream) {
            out.write_all(piece).unwrap();
            if let Poll::Line(line) = live.poll().unwrap() {
                want.push(line.to_string());
            }
        }
        drop((out, live));
        std::fs::remove_file(&grown).unwrap();

        let mut feed = LiveFeed::open(&arena, &view, &models, None, &expected_file, plan()).unwrap();
        let got = lines(&mut feed, &stream, "test");
        eprintln!("{}: {} 行，{} 字节", file.display(), got.len(), got.iter().map(String::len).sum::<usize>());
        assert!(got.len() > 300, "only {} lines", got.len());
        // the seal's stakes differ by design (an import is marked as one) and the import closes its chain with one more
        let unstaked = |lines: &[String]| -> Vec<serde_json::Value> {
            lines.iter().map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap()).filter_map(|mut v| {
                v.as_object_mut().unwrap().remove("stake");
                (!v.as_object().unwrap().is_empty()).then_some(v)
            }).collect()
        };
        assert!(unstaked(&got) == unstaked(&want), "the import's lines differ from the live path's");
    }

    /// The logs `run_through` writes for the replays listed in RADAR_COMPARE_REPLAYS (one path a line), each into
    /// The players come from this machine's player cache whatever their age, nobody is looked up; the tables are the
    /// data folder's.
    #[test]
    #[ignore = "reads replays, the player cache and the tables of this machine"]
    fn logs_for_comparing_two_builds() {
        let (Some(list), Some(out)) = (std::env::var_os("RADAR_COMPARE_REPLAYS"), std::env::var_os("RADAR_COMPARE_OUT")) else { return };
        let data = radar_core::data::dir();
        let cfg = Cfg { data: data.clone(), models: crate::models_dir(&data), region: game::Region::Asia, opts: fetch::Options::default(), personal: false, replays: Vec::new(), plans: Plans::load(Mode::NoApi).ok(), blame: Blame::load() };
        let players = cache::PlayerCache::load(Some(data.join("players.json")));
        for file in std::fs::read_to_string(list).unwrap().lines().map(str::trim).filter(|l| !l.is_empty()).map(PathBuf::from) {
            let id = store::replay_id(file.file_name().unwrap().to_str().unwrap()).unwrap().to_string();
            let (arena, _) = replay::read(&file).unwrap();
            let arena = arena::parse_arena_bytes(&serde_json::to_vec(&arena).unwrap()).unwrap();
            let names: Vec<String> = arena.vehicles.iter().map(|v| v.name.clone()).collect();
            let job = Job { id: id.clone(), file, region: game::Region::Asia, players: players.plan(game::Region::Asia, &names, fetch::Options::default(), u64::MAX).players, full: None, missed: None };
            let started = Instant::now();
            match run_through(&cfg, &Path::new(&out).join(&id), job) {
                Ok(_) => eprintln!("{id}: {:.2}s", started.elapsed().as_secs_f64()),
                Err(e) => eprintln!("{id}: skipped, {e:#}"),
            }
        }
    }

    /// for the replays in RADAR_PLACES_REPLAYS (files or folders, a path list), the share of ships with a place and in
    /// sight while the battle runs, ours and theirs, and what the places add to the packed log. Nobody is looked up;
    /// nothing is written.
    #[test]
    #[ignore = "reads replays, the models and the player cache of this machine"]
    fn places_in_clan_and_ranked_lines() {
        let Some(list) = std::env::var_os("RADAR_PLACES_REPLAYS") else { return };
        let local = PathBuf::from(std::env::var("LOCALAPPDATA").unwrap()).join("potato-radar");
        let (models, expected_file) = (crate::models_dir(&local), local.join("expected.json"));
        let cache = cache::PlayerCache::load(Some(local.join("players.json")));
        let mut files = Vec::new();
        for p in std::env::split_paths(&list) {
            if p.is_dir() {
                store::replays(&p, &mut files);
            } else {
                files.push(p);
            }
        }
        let (mut shares, mut sizes) = ([[0usize; 3]; 2], [0usize; 2]);
        for file in files {
            let Ok((arena, stream)) = replay::read(&file) else { continue };
            let arena = arena::parse_arena_bytes(&serde_json::to_vec(&arena).unwrap()).unwrap();
            let mode = arena.match_group.clone().unwrap_or_default();
            let names: Vec<String> = arena.vehicles.iter().map(|v| v.name.clone()).collect();
            let players = cache.plan(game::Region::Asia, &names, fetch::Options::default(), u64::MAX).players;
            let view = battle::build(&arena, game::Region::Asia, players, &ships::Catalog::load(None), &expected::cached(&expected_file).unwrap_or_default());
            let name = file.file_name().unwrap().to_string_lossy().into_owned();
            let Ok(mut feed) = LiveFeed::open(&arena, &view, &models, None, &expected_file, None) else {
                eprintln!("{name}: no definitions for this client");
                continue;
            };
            let lines = lines(&mut feed, &stream, &name);
            let frames: Vec<Value> = lines.iter().map(|l| serde_json::from_str(l).unwrap()).collect();
            let with = frames.iter().filter(|f| f["live"].get("places").is_some()).count();
            if mode != "clan" && mode != "ranked" {
                assert_eq!(with, 0, "{name}: places in a {mode} battle");
                eprintln!("{name}: {mode}, {} lines, none with places", lines.len());
                continue;
            }
            assert!(with * 2 > frames.len(), "{name}: places in {with} of {} lines", frames.len());
            // [ships, placed, in sight] while running, [ours, theirs]
            let mut share = [[0usize; 3]; 2];
            for f in frames.iter().filter(|f| f["live"]["stage"] == 0) {
                let ally: HashMap<i64, bool> = f["live"]["ship_weights"].as_array().unwrap().iter().filter_map(|w| Some((w["account"].as_i64()?, w["ally"].as_bool()?))).collect();
                for (account, ours) in &ally {
                    let place = f["live"]["places"].as_array().and_then(|ps| ps.iter().find(|p| p["account"].as_i64() == Some(*account)));
                    let s = &mut share[usize::from(!ours)];
                    s[0] += 1;
                    s[1] += usize::from(place.is_some());
                    s[2] += usize::from(place.is_some_and(|p| p["seen"] == true));
                }
            }
            let head = serde_json::to_string(&view).unwrap();
            let packed = |lines: &[String]| radar_core::log_pack::pack(format!("{head}\n{}\n", lines.join("\n")).as_bytes()).unwrap().len();
            let without: Vec<String> = frames
                .iter()
                .map(|f| {
                    let mut f = f.clone();
                    f["live"].as_object_mut().map(|l| l.remove("places"));
                    f.to_string()
                })
                .collect();
            let (a, b) = (packed(&without), packed(&lines));
            let pct = |s: [usize; 3], i: usize| s[i] as f64 * 100.0 / s[0].max(1) as f64;
            eprintln!("{name}: {mode}, {} lines; ours placed {:.0}% seen {:.0}%, theirs placed {:.0}% seen {:.0}%; pack {a} -> {b} bytes", lines.len(), pct(share[0], 1), pct(share[0], 2), pct(share[1], 1), pct(share[1], 2));
            for (t, s) in shares.iter_mut().zip(share) {
                for (x, y) in t.iter_mut().zip(s) {
                    *x += y;
                }
            }
            sizes = [sizes[0] + a, sizes[1] + b];
        }
        let pct = |s: [usize; 3], i: usize| s[i] as f64 * 100.0 / s[0].max(1) as f64;
        eprintln!("all: ours placed {:.1}% seen {:.1}%, theirs placed {:.1}% seen {:.1}%; packs {} -> {} bytes", pct(shares[0], 1), pct(shares[0], 2), pct(shares[1], 1), pct(shares[1], 2), sizes[0], sizes[1]);
    }
}
