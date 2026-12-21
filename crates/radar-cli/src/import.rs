//! the log a battle watched live has. The rows of recent.jsonl come first and at once (the sync `serve` starts with);
//! then, in the background, each battle's players are looked up slowly, its replay is run through the live pipeline
//! on a worker thread, and the log is settled and moved into live-log.
use crate::feed::{LiveFeed, Plans, Poll};
use crate::capture::{self, Capture};
use crate::cw;
use crate::one_battle::{full_inputs, prediction, write_log};
use crate::serve::{local_now, Recent, Served};
use anyhow::{Context, Result};
use radar_core::history::{self, Settler};
use radar_core::live::{self, model::Blame, replay};
use radar_core::plan_a::{seat, Mode};
use radar_core::recent::store::{self, Progress};
use radar_core::recent::{digest, log, Log};
use radar_core::{arena, battle, cache, expected, fetch, game, relay, ships};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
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
    /// `serve`'s lock of history-results.json, which /history and a backup's import write too.
    pub(crate) listing: Arc<Mutex<()>>,
    /// One 录像回放 request at a time (`view`).
    pub(crate) view_busy: Mutex<()>,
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
    pub(crate) fn busy(&self) -> bool {
        self.phase.load(Ordering::Relaxed) != 0
    }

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
    /// This battle's settled session facts, pre-computed during `prepare` when its results layout is known.
    pub(crate) past: Option<history::PastBattle>,
    /// Precomputed `(result, duration)` from `prepare`, persisted by `commit_one` via `history::record_result`.
    pub(crate) outcome: Option<(&'static str, u64)>,
    /// Already-decrypted `(arena_json, stream)` handed from `prepare` to `run_through` so each replay is decrypted once.
    pub(crate) loaded: Option<(Value, Vec<u8>)>,
    /// Earlier in-flight battles in this import run whose logs are not in `live-log` yet, for `Session`.
    pub(crate) extra_past: Vec<history::PastBattle>,
}

impl Job {
    /// The job if everyone was looked up: an import, the learning and a check leave the battle for later otherwise.
    fn complete(self) -> Option<Self> {
        self.missed.is_none().then_some(self)
    }
}

/// Infers the region of one replay from its owner's account id; falls back to `fallback` and logs if absent. A replay
/// of Lesta's client (`lesta`, by its version) is Lesta's whatever the client the program watches.
pub(crate) fn replay_region(file: &Path, fallback: game::Region, lesta: bool, id: &str) -> game::Region {
    if lesta {
        return game::Region::Ru;
    }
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

/// What a replay worker (`fill`) hands back to `once` to commit into `live-log` in battle order.
pub(crate) enum Staged {
    /// Complete log staged in `stage` for `account`; `once` moves it into `live-log` in battle order.
    File { path: PathBuf, account: i64 },
    /// Already committed directly into `live-log` (test fillers).
    #[cfg_attr(not(test), allow(dead_code))]
    Done(Log),
}

/// (arena JSON, packet stream) of a finished replay: `replay::read`, or a test's.
pub(crate) type Read = dyn Fn(&Path) -> Result<(Value, Vec<u8>)> + Send + Sync;
/// Stages a job's log in the given temporary folder and returns `Staged` for `once` to commit in battle order.
pub(crate) type Fill = dyn Fn(&Cfg, &Path, Job) -> Result<Staged> + Send + Sync;

/// The file that says an import was begun and from when its battles are (civil seconds, as
/// `history::parse_battle_time` counts them). It stays until every battle has its log, so an import cut short by
/// closing the program carries on at the next start.
fn marker(data: &Path) -> PathBuf {
    data.join("import.json")
}

/// An import was cut short: the marker is a plain file (a link or a folder under its name starts nothing).
fn resumes(data: &Path) -> bool {
    radar_core::own::file(&marker(data))
}

/// Runs for as long as `serve` does: an import the marker says was cut short at once, then one per click (`kicked`).
/// After each import `learner` looks again: the battles it filled now have logs the personal correction learns from.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run(cfg: Arc<Cfg>, recent: Arc<Recent>, state: Arc<Mutex<Served>>, status: Arc<Status>, mut kicked: UnboundedReceiver<()>, read: Arc<Read>, fill: Arc<Fill>, learner: Option<crate::learn::Learner>) {
    let marker = marker(&cfg.data);
    let mut resume = resumes(&cfg.data);
    loop {
        if !resume {
            if kicked.recv().await.is_none() {
                return;
            }
            // one that left battles for later keeps its start: a click then goes on with the same month
            if radar_core::own::absent(&marker) {
                let now = history::parse_battle_time(&local_now().replace(['-', ':'], "").replace('T', "_")).unwrap_or_default();
                if let Err(e) = cache::replace(&marker, json!({ "since": now - DAYS * 86_400 }).to_string()) {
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
            Ok(0) => drop(radar_core::own::remove_file(&marker)),
            Ok(left) => eprintln!("导入录像：{left} 局的战绩没查到，下次启动或再点一次接着补"),
            Err(e) => eprintln!("导入录像中断: {e:#}"),
        }
        if let Some(l) = &learner {
            l.kick();
        }
        while kicked.try_recv().is_ok() {} // clicks during the run asked for what it was doing
        // after: a click from here on finds the phase 0 and its kick waits in the channel for the next run
        status.phase.store(0, Ordering::Relaxed);
    }
}

/// Ensures `dir` exists as a folder of the radar's own (never a link or junction).
fn ensure_own_dir(dir: &Path) -> Result<()> {
    if radar_core::own::absent(dir) {
        std::fs::create_dir_all(dir)?;
    }
    anyhow::ensure!(radar_core::own::dir(dir), "{} 不是本程序自己的目录", dir.display());
    Ok(())
}

/// Renames a staged log into `logs` only after verifying `logs` is a folder of our own and `dest` is not a link.
/// A log of this battle that came meanwhile (a backup imported, `.jsonl` or `.pack`) is kept, never replaced.
// shortcut: checked, then renamed; a log written in the microseconds between is replaced; no-overwrite MoveFileExW if that ever matters
fn commit_log(logs: &Path, staged: &Path, dest: &Path, account: i64) -> Result<Log> {
    ensure_own_dir(logs)?;
    let there = [dest.to_path_buf(), dest.with_extension("pack")];
    if !there.iter().all(|p| radar_core::own::absent(p)) {
        anyhow::ensure!(there.iter().all(|p| radar_core::own::absent(p) || radar_core::own::file(p)), "{} 不是普通文件", dest.display());
        return Ok(log::facts(dest, account));
    }
    std::fs::rename(staged, dest)?;
    Ok(log::facts(dest, account))
}

/// One import of the random battles since `since`. Returns how many it left for the next (their lookups failed for a
/// reason that may pass).
async fn once(cfg: &Arc<Cfg>, recent: &Arc<Recent>, state: &Mutex<Served>, status: &Arc<Status>, since: i64, read: &Arc<Read>, fill: &Arc<Fill>) -> Result<usize> {
    let started = Instant::now();
    let logs = cfg.data.join("live-log");
    ensure_own_dir(&logs)?;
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
        .filter(|r| matches!(r.mode.as_str(), "pvp" | "ranked") && history::parse_battle_time(&r.id).is_some_and(|t| t >= since) && ["jsonl", "pack"].iter().all(|x| radar_core::own::absent(&logs.join(format!("{}.{x}", r.id)))))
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

    // the replays run in parallel on threads of their own, below normal priority (the game may be running), at most
    // half the cores (user, 2026-12-13: "并行加速"). Each battle's 90-minute Session gets any still-running predecessors
    // from `extra_past` (or waits if a predecessor lacks precomputed facts), and logs/results commit in battle order.
    let workers = std::thread::available_parallelism().map_or(1, |n| n.get() / 2).clamp(1, 4);
    let (jobs, taken) = std::sync::mpsc::sync_channel::<(usize, Job)>(workers * 2);
    let taken = Arc::new(Mutex::new(taken));
    let (report, mut reports) = tokio::sync::mpsc::unbounded_channel::<(usize, String, Result<Staged>)>();
    let stage = cfg.data.join("import-tmp");
    radar_core::own::remove_dir_all(&stage)?; // what a run that was cut short left
    ensure_own_dir(&stage)?;
    for _ in 0..workers {
        let (cfg, fill, taken, report, stage) = (cfg.clone(), fill.clone(), taken.clone(), report.clone(), stage.clone());
        std::thread::spawn(move || {
            // SAFETY: changes the priority of the calling thread only
            unsafe { windows_sys::Win32::System::Threading::SetThreadPriority(windows_sys::Win32::System::Threading::GetCurrentThread(), windows_sys::Win32::System::Threading::THREAD_PRIORITY_BELOW_NORMAL) };
            loop {
                // the lock is held while waiting for a job, not while working on it
                let Ok((seq, job)) = taken.lock().unwrap_or_else(|e| e.into_inner()).recv() else { return };
                let (id, began) = (job.id.clone(), Instant::now());
                let job_stage = stage.join(&id);
                let done = fill(&cfg, &job_stage, job);
                eprintln!("{id}: 导入重放 {:.1}s", began.elapsed().as_secs_f64());
                if report.send((seq, id, done)).is_err() {
                    return;
                }
            }
        });
    }
    drop(report);

    let clients = fetch::Clients::slow()?;
    struct Committer<'a> {
        cfg: &'a Arc<Cfg>,
        recent: &'a Arc<Recent>,
        status: &'a Arc<Status>,
        clients: &'a fetch::Clients,
        read: &'a Arc<Read>,
        fill: &'a Arc<Fill>,
        logs: &'a Path,
        stage: &'a Path,
        filled: usize,
        skipped: usize,
        commit_seq: usize,
        ready: BTreeMap<usize, (String, Result<Staged>)>,
        in_flight: Vec<(usize, String, i64, Option<history::PastBattle>, Option<(&'static str, u64)>)>,
        committed_past: Vec<history::PastBattle>,
        job_deps: HashMap<usize, (PathBuf, Vec<String>)>,
        failed_ids: HashSet<String>,
        shared_cache: Option<cache::PlayerCache>,
        dirty_cache: usize,
    }
    impl Committer<'_> {
        async fn flush_cache(&mut self) {
            if self.dirty_cache == 0 {
                return;
            }
            let Some(mut cache) = self.shared_cache.take() else { return };
            match tokio::task::spawn_blocking(move || {
                let r = cache.merge_save();
                (cache, r)
            })
            .await
            {
                Ok((saved, Ok(()))) => {
                    self.dirty_cache = 0;
                    self.shared_cache = Some(saved);
                }
                Ok((saved, Err(e))) => {
                    eprintln!("玩家缓存保存失败: {e:#}");
                    self.shared_cache = Some(saved);
                }
                Err(e) => eprintln!("玩家缓存保存任务失败: {e:#}"),
            }
        }

        fn committed_extra(&self, start_k: i64) -> Vec<history::PastBattle> {
            self.committed_past
                .iter()
                .filter(|pb| start_k >= pb.start_secs - 60 && start_k - pb.start_secs <= 5_520)
                .cloned()
                .collect()
        }

        async fn commit_one(&mut self, seq: usize, id: String, mut done: Result<Staged>) {
            let found = self.in_flight.iter().find(|(s, _, _, _, _)| *s == seq).map(|(_, _, _, pb, oc)| (pb.clone(), *oc));
            let (mut past, mut outcome) = found.unwrap_or((None, None));
            self.in_flight.retain(|(s, _, _, _, _)| *s != seq);
            if let Some((file, deps)) = self.job_deps.remove(&seq) {
                if done.is_ok() && deps.iter().any(|d| self.failed_ids.contains(d)) {
                    self.flush_cache().await;
                    let redo_stage = self.stage.join(&id);
                    done = match radar_core::own::remove_dir_all(&redo_stage) {
                        Err(e) => Err(e.into()),
                        Ok(()) => match prepare(self.cfg, self.clients, &id, &file, self.read, true, None, None, Some(&mut self.shared_cache)).await.map(Job::complete) {
                            Ok(Some(mut job)) => {
                                self.dirty_cache += 1;
                                if self.dirty_cache >= 10 {
                                    self.flush_cache().await;
                                }
                                let start_k = history::parse_battle_time(&job.id).unwrap_or_default();
                                past = job.past.clone();
                                outcome = job.outcome;
                                let extra = self.committed_extra(start_k);
                                job.extra_past = extra;
                                let (cfg_c, fill_c, stage_c) = (self.cfg.clone(), self.fill.clone(), redo_stage);
                                tokio::task::spawn_blocking(move || fill_c(&cfg_c, &stage_c, job)).await.unwrap_or_else(|e| Err(e.into()))
                            }
                            Ok(None) => {
                                self.dirty_cache += 1;
                                if self.dirty_cache >= 10 {
                                    self.flush_cache().await;
                                }
                                Err(anyhow::anyhow!("前序对局失败后重查未全"))
                            }
                            Err(e) => Err(e),
                        },
                    };
                }
            }
            let committed = match done {
                Ok(Staged::File { path, account }) => {
                    let dest = self.logs.join(format!("{id}.jsonl"));
                    let res = commit_log(self.logs, &path, &dest, account);
                    let _ = radar_core::own::remove_dir_all(&self.stage.join(&id));
                    res
                }
                Ok(Staged::Done(log)) => Ok(log),
                Err(e) => {
                    let _ = radar_core::own::remove_dir_all(&self.stage.join(&id));
                    Err(e)
                }
            };
            match committed {
                Ok(log) => {
                    self.filled += 1;
                    if let Some(pb) = past {
                        self.committed_past.push(pb);
                    }
                    self.recent.relog(&id, log);
                    // Only persist this battle's result into history-results.json (O(1) instead of rescanning all logs).
                    let _held = self.cfg.listing.lock().unwrap_or_else(|e| e.into_inner());
                    history::record_result(&self.cfg.data.join("history-results.json"), &self.cfg.replays, &self.cfg.models.join("defs"), &id, outcome);
                }
                Err(e) => {
                    self.failed_ids.insert(id.clone());
                    self.skipped += 1;
                    eprintln!("{id}: 导入跳过，{e:#}");
                }
            }
            self.status.finished(&id);
        }

        async fn drain_ready(&mut self, reports: &mut tokio::sync::mpsc::UnboundedReceiver<(usize, String, Result<Staged>)>) {
            while let Ok((seq, rid, done)) = reports.try_recv() {
                self.ready.insert(seq, (rid, done));
            }
            while let Some((rid, done)) = self.ready.remove(&self.commit_seq) {
                let seq = self.commit_seq;
                self.commit_one(seq, rid, done).await;
                self.commit_seq += 1;
            }
        }
    }

    let mut left = Vec::new();
    let mut next_seq = 0usize;
    let mut c = Committer {
        cfg,
        recent,
        status,
        clients: &clients,
        read,
        fill,
        logs: &logs,
        stage: &stage,
        filled: 0,
        skipped: 0,
        commit_seq: 0,
        ready: BTreeMap::new(),
        in_flight: Vec::new(),
        committed_past: Vec::new(),
        job_deps: HashMap::new(),
        failed_ids: HashSet::new(),
        shared_cache: None,
        dirty_cache: 0,
    };

    // a battle whose lookups failed for a passing reason is tried once more after the others
    for round in 0..2 {
        let batch = std::mem::take(if round == 0 { &mut todo } else { &mut left });
        if round == 1 && !batch.is_empty() {
            c.flush_cache().await;
            while c.commit_seq < next_seq {
                c.drain_ready(&mut reports).await;
                if c.commit_seq < next_seq {
                    if let Some((seq, rid, done)) = reports.recv().await {
                        c.ready.insert(seq, (rid, done));
                    } else {
                        break;
                    }
                }
            }
        }
        for (id, file) in batch {
            c.drain_ready(&mut reports).await;
            // a battle being played goes first: its lookups, and what it writes into the player cache;
            // drop the in-memory cache across the pause so the next prepare reloads upgrades from disk
            let mut paused = false;
            while state.lock().unwrap().fetching {
                if !paused {
                    paused = true;
                    c.flush_cache().await;
                    if c.dirty_cache == 0 {
                        c.shared_cache = None;
                    }
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            if paused && c.shared_cache.is_some() {
                c.flush_cache().await;
                if c.dirty_cache == 0 {
                    c.shared_cache = None;
                }
            }
            match prepare(cfg, &clients, &id, &file, read, true, None, None, Some(&mut c.shared_cache)).await.map(Job::complete) {
                Ok(Some(mut job)) => {
                    c.dirty_cache += 1;
                    if c.dirty_cache >= 10 {
                        c.flush_cache().await;
                    }
                    let start_k = history::parse_battle_time(&job.id).unwrap_or_default();
                    c.drain_ready(&mut reports).await;
                    // If an earlier in-flight battle within 90m has no precomputed PastBattle (e.g. Lesta or mock),
                    // wait until it has committed to live-log and history-results.json before dispatching this one.
                    if let Some(wait_seq) = c.in_flight.iter().filter(|(_, _, sj, pb, _)| pb.is_none() && start_k >= *sj - 60 && start_k - *sj <= 5_520).map(|(s, _, _, _, _)| *s).max() {
                        while c.commit_seq <= wait_seq {
                            c.drain_ready(&mut reports).await;
                            if c.commit_seq <= wait_seq {
                                if let Some((seq, rid, done)) = reports.recv().await {
                                    c.ready.insert(seq, (rid, done));
                                } else {
                                    break;
                                }
                            }
                        }
                    }
                    let mut deps = Vec::new();
                    let mut extra = c.committed_extra(start_k);
                    for (_, jid, sj, pb, _) in &c.in_flight {
                        if start_k >= *sj - 60 && start_k - *sj <= 5_520 {
                            if let Some(pb) = pb {
                                deps.push(jid.clone());
                                extra.push(pb.clone());
                            }
                        }
                    }
                    job.extra_past = extra;
                    let seq = next_seq;
                    next_seq += 1;
                    c.in_flight.push((seq, job.id.clone(), start_k, job.past.clone(), job.outcome));
                    c.job_deps.insert(seq, (file.clone(), deps));
                    let mut pending = (seq, job);
                    loop {
                        match jobs.try_send(pending) {
                            Ok(()) => break,
                            Err(std::sync::mpsc::TrySendError::Full(returned)) => {
                                pending = returned;
                                c.drain_ready(&mut reports).await;
                                if let Some((rseq, rid, done)) = reports.recv().await {
                                    c.ready.insert(rseq, (rid, done));
                                    c.drain_ready(&mut reports).await;
                                } else {
                                    break;
                                }
                            }
                            Err(std::sync::mpsc::TrySendError::Disconnected(_)) => break,
                        }
                    }
                }
                Ok(None) => {
                    c.dirty_cache += 1;
                    if c.dirty_cache >= 10 {
                        c.flush_cache().await;
                    }
                    left.push((id, file));
                }
                Err(e) => {
                    c.skipped += 1;
                    eprintln!("{id}: 导入跳过，{e:#}");
                    status.finished(&id);
                }
            }
        }
    }
    c.flush_cache().await;
    drop(jobs);
    while let Some((seq, id, done)) = reports.recv().await {
        c.ready.insert(seq, (id, done));
        c.drain_ready(&mut reports).await;
    }
    c.drain_ready(&mut reports).await;
    c.flush_cache().await;
    let (filled, skipped) = (c.filled, c.skipped);
    let _ = radar_core::own::remove_dir_all(&stage);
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
#[allow(clippy::too_many_arguments)]
async fn prepare(
    cfg: &Cfg,
    clients: &fetch::Clients,
    id: &str,
    file: &Path,
    read: &Arc<Read>,
    only_random: bool,
    relay: Option<&relay::Relay>,
    preloaded: Option<(Value, Vec<u8>)>,
    mut shared_cache: Option<&mut Option<cache::PlayerCache>>,
) -> Result<Job> {
    // one battle at a time, whoever asks (an import, the lookups for the personal correction, 录像回放): each reads
    // the player cache, adds to it and writes it back, and together they stay at the slow clients' pace
    static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _one = ONE.lock().await;
    let began = Instant::now();
    let (arena_json, stream) = match preloaded {
        Some(pair) => pair,
        None => {
            let (read, path) = (read.clone(), file.to_path_buf());
            tokio::task::spawn_blocking(move || read(&path)).await??
        }
    };
    if ships::Catalog::load_for(Some(cfg.data.join("ships-extra.json")), false).plays_test_ship(&arena_json) {
        anyhow::bail!("本人开的是测试船，不读");
    }
    let arena = arena::parse_arena_bytes(&serde_json::to_vec(&arena_json)?)?;
    if only_random && !arena.recorded() {
        anyhow::bail!("不是纯真人随机战或排位");
    }
    let defs = live::Defs::load_cached(&cfg.models.join("defs"), arena.client_version_from_xml.as_deref().context("录像里没有客户端版本")?)?;
    let opts = cfg.opts.of(&arena);
    let region = replay_region(file, cfg.region, arena.lesta(), id);
    let cw = cw::is_wg_cw(&arena, region);
    let file_of = cfg.data.join("players.json");
    let use_shared = shared_cache.is_some();
    let mut cache = match shared_cache.as_ref().and_then(|s| s.as_ref()) {
        Some(_) => shared_cache.as_deref_mut().and_then(Option::take).unwrap(),
        None => tokio::task::spawn_blocking(move || cache::PlayerCache::load(Some(file_of))).await?,
    };
    // everyone by the id in the replay's roster: no name search (none at all on the China server or cross-server WG CW)
    let ids = if cw {
        live::replay::matched_wg_clan_accounts_shared(defs, &stream, &arena).unwrap_or_default()
    } else {
        live::replay::accounts_for_shared(defs, &stream, &arena.vehicles)
    };
    let plan = cache.roster_plan(region, &arena, opts, &ids);
    let before = clients.vortex.started();
    let (mut players, asked) = if cw && !cw::all_in_region(&arena, &plan.players, region) {
        let mut players = plan.players.clone();
        let asked = cw::fetch_plan(clients, region, &plan, opts, |i, u| players[i].apply(u)).await;
        (players, asked)
    } else if !cw && cw::has_foreign_wg(&plan.players, region) {
        let mut players = plan.players.clone();
        let asked = cw::fetch_wg_plan(clients, region, &plan, opts, |i, u| players[i].apply(u)).await;
        (players, asked)
    } else {
        lookup(clients, region, &plan, opts, id, relay).await
    };
    let mut full = None;
    if opts.mode == Mode::Full {
        if let Some(got) = full_inputs(clients, region, &players, opts, cfg.data.join("clans.json"), &FULL_TRIES, None).await {
            for (i, update) in got.filled {
                players[i].apply(update);
            }
            full = Some((got.inputs, got.missing));
        }
    }
    if only_random || region != game::Region::Cn {
        // Replaying a CN recording from another time must not replace today's account for a reused name.
        if cw {
            cache.store_wg_clan(&plan, &players, opts, true);
        } else {
            cache.store(region, &plan, &players, opts, true);
        }
        if !use_shared {
            let save_res = tokio::task::spawn_blocking(move || {
                let r = cache.merge_save();
                (cache, r)
            })
            .await;
            match save_res {
                Ok((_, Err(e))) => eprintln!("玩家缓存保存失败: {e:#}"),
                Err(e) => eprintln!("玩家缓存保存失败: {e:#}"),
                Ok((_, Ok(()))) => {}
            }
        } else if let Some(slot) = shared_cache {
            *slot = Some(cache);
        }
    } else if let Some(slot) = shared_cache {
        *slot = Some(cache);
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
    let (past, outcome) = past_and_outcome(id, &arena_json, &arena, &stream, &players);
    Ok(Job { id: id.into(), file: file.into(), region, players, full, missed, past, outcome, loaded: Some((arena_json, stream)), extra_past: Vec::new() })
}

#[cfg(test)]
fn past_battle(id: &str, arena_json: &Value, arena: &arena::Arena, stream: &[u8], players: &[fetch::RawPlayer]) -> Option<history::PastBattle> {
    past_and_outcome(id, arena_json, arena, stream, players).0
}

/// Pre-computes a battle's 90-minute session facts and `(result, duration)` from its already-read replay.
fn past_and_outcome(id: &str, arena_json: &Value, arena: &arena::Arena, stream: &[u8], players: &[fetch::RawPlayer]) -> (Option<history::PastBattle>, Option<(&'static str, u64)>) {
    let Some(results) = replay::results(stream) else {
        return (None, None);
    };
    let outcome = replay::outcome(&results);
    let past = (|| {
        let start_secs = history::parse_battle_time(id)?;
        let (result, dur) = outcome?;
        let dur = if dur > 0 { dur.min(86_400) as i64 } else { 900 };
        let cols = digest::columns_of(arena_json, &results)?;
        // Lesta's public results have no per-player damage column: no facts, the battle waits for the ones before it
        if cols.own_full {
            return None;
        }
        let damage = cols.damage;
        let dmg: HashMap<i64, i64> = results["playersPublicInfo"]
            .as_object()?
            .values()
            .filter_map(|v| {
                let arr = v.as_array()?;
                Some((arr.first()?.as_i64()?, arr.get(damage)?.as_f64()? as i64))
            })
            .collect();
        let mut list = Vec::new();
        for (v, raw) in arena.vehicles.iter().zip(players) {
            let Some(acc) = raw.account_id.as_deref().and_then(|s| s.parse::<i64>().ok()).filter(|&a| a > 0) else {
                continue;
            };
            let is_ally = v.is_ally();
            let won = matches!((result, is_ally), ("win", true) | ("loss", false));
            list.push(history::PastPlayer { account: acc, ship: v.ship_id.to_string(), won, damage: dmg.get(&acc).copied() });
        }
        Some(history::PastBattle { id: id.into(), start_secs, end_secs: start_secs.saturating_add(dur), players: list })
    })();
    (past, outcome)
}

/// Builds the 90-minute `Session` from committed `live-log` battles plus still-in-flight predecessors (`extra_past`).
fn session_with_extra(logs: &Path, results_cache: &Path, expected: &expected::ExpectedMap, battle_date_time: &str, extra_past: &[history::PastBattle]) -> seat::Session {
    let Some(before_secs) = history::parse_battle_time(battle_date_time) else {
        return seat::Session::default();
    };
    let mut past = history::recent_battles(logs, results_cache, before_secs, 5_400);
    for b in extra_past {
        if before_secs - b.start_secs <= 0 || before_secs - b.start_secs > 5_400 || b.end_secs > before_secs {
            continue;
        }
        match past.iter().position(|p| p.id == b.id) {
            Some(i) if past[i].players.iter().all(|p| p.damage.is_none()) && b.players.iter().any(|p| p.damage.is_some()) => {
                past[i] = b.clone();
            }
            None => past.push(b.clone()),
            Some(_) => {}
        }
    }
    seat::Session::from_battles(&past, expected)
}

/// The battle `id` made again from its replay, as a pack, for the server's check (`upload::send_again`; user, 2026-12-17:
/// "改成再让客户端生成一次pack来复验"): run through as an import would, in `again-tmp` beside the data, which is emptied
/// after. None when the replay is gone or will not run.
pub(crate) async fn again(cfg: &Arc<Cfg>, id: &str) -> Option<Vec<u8>> {
    let made = async {
        let stage = cfg.data.join("again-tmp");
        anyhow::ensure!(radar_core::own::under(&cfg.data, &stage), "{} 不是本程序自己的目录", stage.display());
        let file = radar_core::upload::find_replay(&cfg.replays, id).context("录像已经不在了")?;
        let read: Arc<Read> = Arc::new(|f: &Path| replay::read(f));
        let job = prepare(cfg, &fetch::Clients::slow()?, id, &file, &read, false, None, None, None).await?.complete().context("有人的战绩没查到")?;
        let cfg = cfg.clone();
        tokio::task::spawn_blocking(move || -> Result<Vec<u8>> {
            let (staged, _) = run_through(&cfg, &stage, job, true)?;
            let packed = radar_core::log_pack::pack(&std::fs::read(&staged)?);
            let _ = radar_core::own::remove_dir_all(&stage);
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
    let (started, mut done, mut left, mut failed) = (Instant::now(), 0, 0, 0);
    for (id, file) in todo {
        let expected = expected::cached(&cfg.data.join("expected.json")).unwrap_or_default();
        // a battle being played and an import go first
        while state.lock().unwrap().fetching || status.phase.load(Ordering::Relaxed) != 0 {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        if seat::logged(&cfg.data, &id).is_some() {
            continue; // an import gave it a log meanwhile
        }
        let seats = async {
            let Some(job) = prepare(&cfg, &clients, &id, &file, &read, true, None, None, None).await?.complete() else { return Ok(false) };
            let (arena, _) = replay::read(&job.file)?;
            let arena = arena::parse_arena_bytes(&serde_json::to_vec(&arena)?)?;
            // the tables as they are on disk now (the startup's updates of them may have landed meanwhile), the realm's
            let catalog = ships::Catalog::load_for(Some(cfg.data.join("ships-extra.json")), arena.lesta());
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

/// One battle's log (`run_through`), staged in `stage` for `once` to move into `live-log` in battle order.
pub(crate) fn fill(cfg: &Cfg, stage: &Path, job: Job) -> Result<Staged> {
    let (path, account) = run_through(cfg, stage, job, false)?;
    Ok(Staged::File { path, account })
}

/// Whether `file` (or its parent directory) lies inside `dir`, normalizing case and `..` when `dir` exists.
fn inside(file: &Path, dir: &Path) -> bool {
    if file.starts_with(dir) {
        return true;
    }
    let Ok(d) = std::fs::canonicalize(dir) else { return false };
    std::fs::canonicalize(file).is_ok_and(|f| f.starts_with(&d))
        || file.parent().and_then(|p| std::fs::canonicalize(p).ok()).is_some_and(|p| p.starts_with(&d))
}

/// As in a live battle, a fresh shared row saves the direct lookup (录像回放 only).
async fn lookup(clients: &fetch::Clients, region: game::Region, plan: &fetch::Plan, opts: fetch::Options, id: &str, relay: Option<&relay::Relay>) -> (Vec<fetch::RawPlayer>, usize) {
    let mut players = plan.players.clone();
    let mut fetch_plan = plan.clone();
    if let Some(answer) = match relay {
        Some(r) => r.lookup(region, relay::ids(&plan.players).into_iter().map(|(_, id)| id).collect(), Vec::new(), Vec::new(), 0).await,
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
    fetch::fetch_progressive(clients, region, &fetch_plan, opts, |i, update| players[i].apply(update)).await;
    (players, asked)
}

// The window uses this id only to locate the scratch log. Replace one copy across successive repairs.
const REPAIRED_VIEW: &str = "00000000_000000";

/// None means the history belongs to a different battle. An empty map means a complete match.
fn cn_missing(battle: &Value, arena: &arena::Arena) -> Option<HashMap<String, Option<i64>>> {
    if battle["region"] != "CN" { return None; }
    matching_history(battle, arena, None)
}

fn matching_history(battle: &Value, arena: &arena::Arena, wg: Option<&HashMap<String, replay::RosterAccount>>) -> Option<HashMap<String, Option<i64>>> {
    if arena.lesta() || arena.date_time.is_none() || battle["date_time"].as_str() != arena.date_time.as_deref() {
        return None;
    }
    let mut missing = HashMap::new();
    let mut seen = HashSet::new();
    for side in ["allies", "enemies"] {
        for p in battle[side]["players"].as_array()? {
            let v = arena.vehicles.iter().find(|v| p["name"] == v.name && v.is_ally() == (side == "allies")
                && p["ship"]["id"] == v.ship_id && p["is_self"] == (v.relation == 0))?;
            if !seen.insert(&v.name) { return None; }
            if let Some(ids) = wg {
                let id = p["account_id"].as_str()?.parse::<i64>().ok()?;
                if ids.get(&v.name)?.human != Some(id) { return None; }
            }
            if (p["status"] == "unavailable" || p["status"] == "not-found") && !arena.bot_vehicle(v) {
                let known = match &p["account_id"] {
                    Value::Null => None,
                    Value::String(id) => Some(id.parse::<i64>().ok()?),
                    _ => return None,
                };
                missing.insert(v.name.clone(), known);
            }
        }
    }
    (seen.len() == arena.vehicles.len()).then_some(missing)
}

/// Only the playback copy's failed rows and their team averages change. Never rewrite historical
/// inputs, predictions, live frames or the original packed log.
fn repaired_view(cfg: &Cfg, old: &[u8], arena: &arena::Arena, fetch: impl FnOnce(&HashMap<String, Option<i64>>) -> Result<Vec<fetch::RawPlayer>>) -> Result<Option<Vec<u8>>> {
    let end = old.iter().position(|&b| b == b'\n').unwrap_or(old.len());
    let mut head: Value = serde_json::from_slice(&old[..end])?;
    let battle = head.get_mut("battle").context("历史阵容不完整")?;
    let Some(missing) = cn_missing(battle, arena) else { return Ok(None) };
    if missing.is_empty() { return Ok(None); }
    let mut rows: HashMap<_, _> = fetch(&missing)?.into_iter()
        .filter(|p| p.account_id.is_some() && p.status != fetch::Status::Bot && missing.contains_key(&p.name))
        .map(|p| (p.name.clone(), p)).collect();
    let catalog = ships::Catalog::load_for(Some(cfg.data.join("ships-extra.json")), false);
    let expected = expected::cached(&cfg.data.join("expected.json")).unwrap_or_default();
    let mut filled = 0;
    for side in ["allies", "enemies"] {
        let before = filled;
        let team = &mut battle[side];
        let players = team["players"].as_array_mut().unwrap();
        for p in players.iter_mut() {
            let Some(row) = rows.remove(p["name"].as_str().unwrap_or_default()) else { continue };
            if !p["account_id"].is_null() && p["account_id"].as_str() != row.account_id.as_deref() { continue; }
            if matches!(row.status, fetch::Status::Unavailable | fetch::Status::NotFound) {
                p["account_id"] = json!(row.account_id);
                p["status"] = json!(row.status);
                p["error"] = json!(row.error);
                filled += 1;
                continue;
            }
            let ship = serde_json::from_value::<ships::Ship>(p["ship"].clone())
                .unwrap_or_else(|_| catalog.get(p["ship"]["id"].as_str().unwrap_or_default()));
            let view = battle::player_view(row, ship, p["is_self"] == true, &catalog, &expected);
            let mut new = serde_json::to_value(view)?;
            // ranked::attach set the ranked equivalent before the random stats were available.
            if p["ranked"]["eq"]["score"].is_number() {
                new["score"] = p["score"].take();
                new["score_band"] = p["score_band"].take();
            }
            for key in ["ranked", "seen", "recent", "karma"] {
                if new[key].is_null() && !p[key].is_null() { new[key] = p[key].take(); }
            }
            *p = new;
            filled += 1;
        }
        if filled == before { continue; }
        for (key, path) in [("avg_score", "/score"), ("avg_win_rate", "/overall/win_rate"), ("avg_damage_ratio", "/ship_stats/damage_ratio_adj")] {
            let values: Vec<_> = team["players"].as_array().unwrap().iter().filter_map(|p| p.pointer(path)?.as_f64()).collect();
            team[key] = json!((!values.is_empty()).then(|| values.iter().sum::<f64>() / values.len() as f64));
        }
    }
    if filled == 0 { return Ok(None); }
    let mut log = serde_json::to_vec(&head)?;
    log.extend_from_slice(&old[end..]);
    Ok(Some(log))
}

fn repair_history(cfg: &Cfg, relay: Option<&relay::Relay>, id: &str, header: &Value, stream: &[u8], old: &[u8]) -> Result<bool> {
    let arena = arena::parse_arena_bytes(&serde_json::to_vec(header)?)?;
    let fixed = repaired_view(cfg, old, &arena, |missing| {
        if replay::results(stream).is_none() || ships::Catalog::load_for(Some(cfg.data.join("ships-extra.json")), false).plays_test_ship(header) {
            return Ok(Vec::new());
        }
        let defs = live::Defs::load_cached(&cfg.models.join("defs"), arena.client_version_from_xml.as_deref().context("录像里没有客户端版本")?)?;
        let Some(ids) = replay::matched_cn_accounts_shared(defs, stream, &arena) else { return Ok(Vec::new()) };
        let region = game::Region::Cn;
        let mut subset = arena.clone();
        subset.vehicles.retain(|v| {
            let Some(&known) = missing.get(&v.name) else { return false };
            let Some(id) = ids.get(&v.name).and_then(|r| r.human) else { return false };
            known.is_none_or(|old| old == id)
        });
        if subset.vehicles.is_empty() { return Ok(Vec::new()); }
        let opts = fetch::Options { mode: Mode::NoApi, yuyuko: false, karma: cfg.opts.karma };
        // A historical namesake must never replace the current owner of a cached name.
        let cache = cache::PlayerCache::load(Some(cfg.data.join("players.json")));
        let plan = cache.roster_plan(region, &subset, opts, &ids);
        let own = relay.and_then(|_| relay::Relay::new(&cfg.data).ok());
        let clients = fetch::Clients::new()?;
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
        let (players, asked) = runtime.block_on(lookup(&clients, region, &plan, opts, id, own.as_ref()));
        eprintln!("{id}: 国服回放缺 {} 人，录像能补编号 {} 人，直查 {asked} 人", missing.len(), subset.vehicles.len());
        Ok(players)
    })?;
    let Some(log) = fixed else { return Ok(false) };
    let stage = cfg.data.join("replay-view");
    anyhow::ensure!(radar_core::own::under(&cfg.data, &stage), "回放目录无效");
    std::fs::create_dir_all(&stage)?;
    let path = stage.join(format!("{REPAIRED_VIEW}.jsonl"));
    anyhow::ensure!(radar_core::own::dir(&stage) && (radar_core::own::absent(&path) || radar_core::own::file(&path)), "回放日志路径无效");
    cache::replace(&path, log)?;
    Ok(true)
}

/// 录像回放 (实验): where the log of one replay is, as {"dir", "id"}, or {"error"}. A battle with a log in the history is
/// shown from that log (CN can repair missing rows in a copy); any other is run through the live pipeline into `replay-view` beside
/// live-log, which the next one empties: it never goes into the history or the stats.
pub(crate) fn view(cfg: Option<&Arc<Cfg>>, relay: Option<&relay::Relay>, file: &Path) -> String {
    let answer = || -> Result<Value> {
        let cfg = cfg.context("后台还没准备好，稍等再试")?;
        let _busy = match cfg.view_busy.try_lock() {
            Ok(g) => g,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => anyhow::bail!("上一次回放还在准备"),
        };
        let name = file.file_name().and_then(|n| n.to_str()).filter(|_| replay::is_replay(file)).context("不是对局录像")?;
        let src_dir = cfg.data.join("replay-view-src");
        let stage = cfg.data.join("replay-view");
        // check the caller's original path against both temp dirs before `file` is shadowed by a staged copy
        anyhow::ensure!(!inside(file, &src_dir) && !inside(file, &stage), "不能直接回放临时目录里的录像");
        let (arena, stream) = replay::read(file)?;
        let logs = cfg.data.join("live-log");
        let cn = !live::lesta::is(&arena) && (cfg.region == game::Region::Cn
            || replay::owner_account(file).and_then(game::Region::from_account) == Some(game::Region::Cn));
        let wg_clan = !cn && !live::lesta::is(&arena) && arena["matchGroup"] == "clan";
        let prefix = store::replay_id(name);
        let stamp = arena["dateTime"].as_str().and_then(crate::serve::parse_replay_stamp);
        // A valid-looking prefix can be another battle's. Only reuse a matching CN history,
        // even when every row already has stats or the selected replay has no settlement.
        if cn {
            let id = stamp.as_deref().context("录像里的对局时间看不懂")?;
            let lineup = arena::parse_arena_bytes(&serde_json::to_vec(&arena)?)?;
            if let Some(old) = history::read_log(&logs, id) {
                let mut lines = old.split(|&b| b == b'\n');
                let same = lines.next().and_then(|line| serde_json::from_slice::<Value>(line).ok())
                    .is_some_and(|h| cn_missing(&h["battle"], &lineup).is_some());
                // A header by itself would produce a zero-length playback. Rebuild it from the
                // selected finished replay if possible; an unfinished replay can still show the header.
                if same && (lines.any(|l| !l.trim_ascii().is_empty()) || replay::results(&stream).is_none()) {
                    match repair_history(cfg, relay, id, &arena, &stream, &old) {
                        Ok(true) => return Ok(json!({ "dir": stage, "id": REPAIRED_VIEW })),
                        Ok(false) => {}
                        Err(e) => eprintln!("{id}: 回放补查失败，沿用历史记录: {e:#}"),
                    }
                    return Ok(json!({ "dir": logs, "id": id }));
                }
            }
            replay::results(&stream).context("录像里没有结算：对局没打完")?;
        }
        if wg_clan {
            // Old logs may have fetched a home-realm namesake. Reuse only a fully verified lineup.
            let id = stamp.as_deref().context("录像里的对局时间看不懂")?;
            if let Some(old) = history::read_log(&logs, id) {
                let lineup = arena::parse_arena_bytes(&serde_json::to_vec(&arena)?)?;
                let same = || {
                    let defs = live::Defs::load_cached(&cfg.models.join("defs"), lineup.client_version_from_xml.as_deref()?).ok()?;
                    let ids = replay::matched_wg_clan_accounts_shared(defs, &stream, &lineup)?;
                    let head: Value = serde_json::from_slice(old.split(|&b| b == b'\n').next()?).ok()?;
                    matching_history(&head["battle"], &lineup, Some(&ids))
                };
                if same().is_some_and(|missing| missing.is_empty()) {
                    return Ok(json!({ "dir": logs, "id": id }));
                }
            }
        }
        // a renamed replay: the id is the battle's own time, and the settler finds it by that prefix, so it gets a copy named so
        let (id, file) = match prefix.filter(|s| !(cn || wg_clan) || stamp.as_deref() == Some(*s)) {
            Some(id) => (id.to_string(), file.to_path_buf()),
            None => {
                let raw = arena["dateTime"].as_str().context("录像里没有对局时间")?;
                let id = crate::serve::parse_replay_stamp(raw).context("录像里的对局时间看不懂")?;
                if prefix.is_none() {
                    radar_core::own::remove_dir_all(&src_dir)?;
                }
                std::fs::create_dir_all(&src_dir)?;
                anyhow::ensure!(radar_core::own::dir(&src_dir), "{} 不是本程序自己的目录", src_dir.display());
                let ext = file.extension().and_then(|e| e.to_str()).unwrap_or("wowsreplay");
                let copy = src_dir.join(format!("{id}_replay.{ext}"));
                if prefix.is_some() {
                    anyhow::ensure!(radar_core::own::absent(&copy) || radar_core::own::file(&copy), "{} 写不进去", copy.display());
                    cache::replace(&copy, std::fs::read(file)?)?;
                } else {
                    anyhow::ensure!(radar_core::own::absent(&copy), "{} 写不进去", copy.display());
                    std::fs::copy(file, &copy)?;
                }
                (id, copy)
            }
        };
        if !cn && !wg_clan && history::read_log(&logs, &id).is_some() {
            return Ok(json!({ "dir": logs, "id": id }));
        }
        if !cn {
            replay::results(&stream).context("录像里没有结算：对局没打完")?;
        }
        if !radar_core::own::absent(&stage) && !radar_core::own::dir(&stage) {
            radar_core::own::remove_dir_all(&stage)?;
        }
        let read: Arc<Read> = Arc::new(|f: &Path| replay::read(f));
        let file = file.as_path();
        // one battle's lookups, as a battle being played makes them: the slow clients are for imports of dozens (user,
        // 2026-12-18: a replay of 24 unknown Lesta players took 35 s with them; "怎么这么慢")
        let clients = fetch::Clients::new()?;
        // multi-threaded: the full mode's lookups use block_in_place
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
        // the shared cache through a client of its own: the server's pooled connections would be driven by this
        // runtime's tasks, which die with it below
        let own = relay.and_then(|_| relay::Relay::new(&cfg.data).map_err(|e| eprintln!("共享缓存不可用: {e:#}")).ok());
        // shown with whoever was found: a replay view goes nowhere, and a later one looks the rest up again
        let job = runtime.block_on(prepare(cfg, &clients, &id, file, &read, false, own.as_ref(), Some((arena, stream)), None))?;
        let missed = job.missed.clone();
        run_through(cfg, &stage, job, true)?;
        Ok(json!({ "dir": stage, "id": id, "missed": missed }))
    };
    answer().unwrap_or_else(|e| json!({ "error": format!("{e:#}") })).to_string()
}

/// One battle's log as `serve` would have written it: the battle with its pre-battle chances (marked `imported`),
/// every live line of the replay's stream, and the settled frame, in `stage`. Returns the file and whose replay it is.
fn run_through(cfg: &Cfg, stage: &Path, job: Job, keep_unrecorded: bool) -> Result<(PathBuf, i64)> {
    let (header, stream) = match job.loaded {
        Some(pair) => pair,
        None => replay::read(&job.file)?,
    };
    let again = stage == cfg.data.join("again-tmp");
    let results = replay::results(&stream).or_else(|| {
        (again && header["matchGroup"] == "pve").then(|| radar_core::research::operation_results(&stream)).flatten()
    }).context("录像里没有结算")?;
    let account = results["accountDBID"].as_i64().context("结算里没有本人")?;
    let arena = arena::parse_arena_bytes(&serde_json::to_vec(&header)?)?;
    // the tables as they are on disk: the program keeps them up to date at every start
    let (catalog, expected_file) = (ships::Catalog::load_for(Some(cfg.data.join("ships-extra.json")), arena.lesta()), cfg.data.join("expected.json"));
    let expected = expected::cached(&expected_file).unwrap_or_default();
    let stats = capture::history(&job.players, &arena, &catalog);
    let mut view = battle::build(&arena, job.region, job.players, &catalog, &expected);
    let logs = cfg.data.join("live-log");
    let session = session_with_extra(&logs, &cfg.data.join("history-results.json"), &expected, &view.date_time, &job.extra_past);
    let personal = cfg.personal.then_some(cfg.data.as_path());
    let mode = cfg.plans.map(|p| p.mode);
    let (win, branch) = prediction(mode, &view, crate::map_id(&arena), &session, personal);
    view.win = win;
    let mut battle = serde_json::to_value(&view)?;
    battle["imported"] = json!(true);
    let seats = serde_json::to_string(&seat::plan_view(&view, &session))?;
    let plan = cfg.plans.map(|p| (p, session, personal.map(Path::to_path_buf)));
    let mut feed = LiveFeed::open(&arena, &view, &cfg.models, None, &expected_file, plan)?;
    let source = if again { "again" } else { "import" };
    let mut capture = Capture::new(&arena, job.region, source, mode, cfg.personal, &catalog, &expected);
    capture.snapshot(&seats, stats, view.win.margin, None, 0, branch);
    feed.capture();
    if let Some((inputs, missing)) = job.full {
        feed.full(inputs, missing);
    }
    let (lines, interrupted) = lines(&mut feed, &stream, &job.id);
    capture.finish(&mut feed, &catalog, interrupted);
    // Operations have no settlement pass in live-log. The replay is already open on regeneration.
    if arena::operation(arena.match_group.as_deref()) && !capture.data.is_null() {
        if let Some(labels) = radar_core::research::labels(&job.file, &header, &results, &capture.data["roster"]) {
            capture.data["labels"] = labels;
        }
    }
    // settled where it is the only log, by the settler `serve` has: it looks at the newest logs of a folder
    if stage.starts_with(&cfg.data) {
        anyhow::ensure!(radar_core::own::under(&cfg.data, stage), "{} 不是本程序自己的目录", stage.display());
    }
    radar_core::own::remove_dir_all(stage)?;
    std::fs::create_dir_all(stage)?;
    anyhow::ensure!(radar_core::own::dir(stage), "{} 不是本程序自己的目录", stage.display());
    let staged = stage.join(format!("{}.jsonl", job.id));
    drop(write_log(&staged, &battle.to_string(), &seats, &lines, &capture.data)?);
    let replays = job.file.parent().context("录像没有文件夹")?.to_path_buf();
    if Settler::new(stage.into(), replays, cfg.blame).with_due(expected_file).with_defs(cfg.models.join("defs")).keep_unrecorded(keep_unrecorded).poll().is_none() {
        eprintln!("{}: 导入的这一局没有结算帧", job.id);
    }
    anyhow::ensure!(radar_core::own::file(&staged), "这局不是要留底的模式，不记");
    Ok((staged, account))
}

/// Every live line of a finished replay's stream, as `one_battle` logs them: one per piece of `pieces`. An error
/// ends them where the live feed would have stopped.
fn lines(feed: &mut LiveFeed, stream: &[u8], id: &str) -> (Vec<String>, bool) {
    let mut out = Vec::new();
    for piece in pieces(stream) {
        match feed.push(piece) {
            Ok(Poll::Line(line)) => out.push(line.to_string()),
            Ok(_) => {}
            Err(e) => {
                eprintln!("{id}: 实况中断: {e:#}");
                return (out, true);
            }
        }
    }
    out.extend(feed.close());
    (out, false)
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
        let cfg = Cfg { models: data.join("models"), region: game::Region::Asia, opts: fetch::Options::default(), personal: false, replays: vec![replays], plans: None, blame: None, data, listing: Default::default(), view_busy: Default::default() };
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
            Ok(Staged::Done(log::facts(&path, 1)))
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
    async fn parallel_import_gives_battle_n_the_session_of_earlier_battles() {
        let (cfg, _recent, _) = folder("parallel_session");
        let _ = std::fs::remove_dir_all(&cfg.data);
        let (logs, replays, defs) = (cfg.data.join("live-log"), cfg.replays[0].clone(), cfg.models.join("defs"));
        for dir in [&logs, &replays, &defs] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(defs.join("15_11_0.json"), r#"{"version":"t","types":[],"entities":[],"hooks":{},"players":{"player":{},"bot":{},"observer":{}}}"#).unwrap();
        let ship = "4279154384";
        std::fs::write(cfg.data.join("expected.json"), json!({ "data": { ship: { "average_damage_dealt": 50_000.0, "average_frags": 0.8, "win_rate": 50.0 } } }).to_string()).unwrap();

        let today = local_now()[..10].replace('-', "");
        let dd_mm_yyyy = format!("{}.{}.{}", &today[6..8], &today[4..6], &today[0..4]);
        let ids = ["120000", "122000", "124000"].map(|t| format!("{today}_{t}"));
        let dts = ["12:00:00", "12:20:00", "12:40:00"].map(|t| format!("{dd_mm_yyyy} {t}"));
        let fixture: Value = serde_json::from_str(include_str!("../../radar-core/tests/fixtures/recent_rows.json")).unwrap();
        let mut rows = String::new();
        for id in &ids {
            let mut r = fixture["rows"][0].clone();
            (r["id"], r["mode"], r["margin"]) = (json!(id), json!("pvp"), Value::Null);
            rows += &format!("{r}\n");
            std::fs::write(replays.join(format!("{id}_x.wowsreplay")), "").unwrap();
        }
        std::fs::write(cfg.data.join("recent.jsonl"), rows).unwrap();

        let mut players = cache::PlayerCache::load(Some(cfg.data.join("players.json")));
        let names = ["Player_01".to_string()];
        let plan = players.plan(game::Region::Asia, &names, fetch::Options::default(), cache::KEEP_SECS);
        let p = fetch::RawPlayer { account_id: Some("101".into()), status: fetch::Status::Ready, ..fetch::RawPlayer::new("Player_01") };
        players.store(game::Region::Asia, &plan, &[p], fetch::Options::default(), true);
        players.save().unwrap();

        let make_stream = |winner: i64, dmg: i64| -> Vec<u8> {
            let mut row = vec![json!(0); 550];
            (row[0], row[1], row[6], row[7], row[438]) = (json!(101), json!("Player_01"), json!(0), json!(4279154384u64), json!(dmg));
            let res = json!({
                "arenaUniqueID": 1,
                "accountDBID": 101,
                "commonList": [0, 0, 0, winner, 0, 0, 0, 0, 600],
                "playersPublicInfo": { "101": row }
            });
            let body = serde_json::to_vec(&res).unwrap();
            let mut payload = (body.len() as u32).to_le_bytes().to_vec();
            payload.extend_from_slice(&body);
            let mut pkt = Vec::new();
            pkt.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            pkt.extend_from_slice(&0u32.to_le_bytes());
            pkt.extend_from_slice(&600.0f32.to_le_bytes());
            pkt.extend_from_slice(&payload);
            pkt
        };

        let (id0, id1) = (ids[0].clone(), ids[1].clone());
        let (dt0, dt1, dt2) = (dts[0].clone(), dts[1].clone(), dts[2].clone());
        let read: Arc<Read> = Arc::new(move |file: &Path| {
            let s = file.to_string_lossy();
            let (dt, winner, dmg) = if s.contains(&id0) {
                (&dt0, 0, 100_000)
            } else if s.contains(&id1) {
                (&dt1, 1, 25_000)
            } else {
                (&dt2, 0, 50_000)
            };
            Ok((
                json!({
                    "vehicles": [{ "id": 1, "name": "Player_01", "relation": 0, "shipId": 4279154384u64 }],
                    "matchGroup": "pvp",
                    "playersPerTeam": 12,
                    "mapName": "spaces/46_Estuary",
                    "dateTime": dt,
                    "clientVersionFromXml": "15,11,0,1",
                    "clientVersionFromExe": "15,11,0,1"
                }),
                make_stream(winner, dmg),
            ))
        });

        let workers = std::thread::available_parallelism().map_or(1, |n| n.get() / 2).clamp(1, 4);
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let sessions = Arc::new(Mutex::new(HashMap::<String, seat::SessionStat>::new()));
        let fill_order = Arc::new(Mutex::new(Vec::<String>::new()));
        let (id0_f, id1_f) = (ids[0].clone(), ids[1].clone());
        let (sessions_f, fill_order_f, barrier_f) = (sessions.clone(), fill_order.clone(), barrier.clone());

        let fill: Arc<Fill> = Arc::new(move |cfg: &Cfg, stage: &Path, job: Job| {
            // Prove true parallel worker overlap: battle 0 waits for battle 1 to enter `fill`,
            // then sleeps so battle 1 finishes `fill` BEFORE battle 0.
            if workers >= 2 {
                if job.id == id0_f {
                    barrier_f.wait();
                    std::thread::sleep(Duration::from_millis(80));
                } else if job.id == id1_f {
                    barrier_f.wait();
                }
            }
            let expected = expected::cached(&cfg.data.join("expected.json")).unwrap_or_default();
            let dt = if job.id == id0_f { &dts[0] } else if job.id == id1_f { &dts[1] } else { &dts[2] };
            let sess = session_with_extra(&cfg.data.join("live-log"), &cfg.data.join("history-results.json"), &expected, dt, &job.extra_past);
            sessions_f.lock().unwrap().insert(job.id.clone(), sess.get(101));
            fill_order_f.lock().unwrap().push(job.id.clone());

            std::fs::create_dir_all(stage)?;
            let staged = stage.join(format!("{}.jsonl", job.id));
            let b = json!({
                "battle": {
                    "allies": { "players": [{ "account_id": "101", "ship": { "id": ship } }] },
                    "enemies": { "players": [] },
                    "win": { "margin": 0.6 },
                    "imported": true
                }
            });
            std::fs::write(&staged, format!("{b}\n"))?;
            Ok(Staged::File { path: staged, account: 101 })
        });

        let recent = Arc::new(Recent::open(store::Store::open(cfg.data.join("recent.jsonl"))));
        let (state, marker, status) = (Arc::new(Mutex::new(Served::default())), marker(&cfg.data), Arc::new(Status::default()));
        let (kick, kicked) = tokio::sync::mpsc::unbounded_channel();
        let task = tokio::spawn(run(cfg.clone(), recent, state, status.clone(), kicked, read, fill, None));
        kick.send(()).unwrap();
        until(|| status.done.load(Ordering::Relaxed) == 3 && !marker.exists()).await;
        task.abort();

        let got = sessions.lock().unwrap();
        assert_eq!(got[&ids[0]], seat::SessionStat::NONE);
        assert_eq!(got[&ids[1]].n, 1);
        assert!((got[&ids[1]].wr - 1.0).abs() < 1e-9);
        assert!((got[&ids[1]].dmg - 1.0).abs() < 1e-9);
        assert_eq!(got[&ids[2]].n, 2);
        assert!((got[&ids[2]].wr - 0.5).abs() < 1e-9);
        assert!((got[&ids[2]].dmg - 0.25).abs() < 1e-9);
        if workers >= 2 {
            let order = fill_order.lock().unwrap();
            assert_eq!(order[0], ids[1], "battle 1 should finish fill before battle 0 in parallel mode: {order:?}");
        }
        for id in &ids {
            assert!(logs.join(format!("{id}.jsonl")).exists());
        }
        std::fs::remove_dir_all(&cfg.data).unwrap();
    }

    #[tokio::test]
    async fn parallel_import_redo_after_failed_predecessor_keeps_committed_session() {
        let (cfg, _recent, _) = folder("parallel_redo_session");
        let _ = std::fs::remove_dir_all(&cfg.data);
        let (logs, replays, defs) = (cfg.data.join("live-log"), cfg.replays[0].clone(), cfg.models.join("defs"));
        for dir in [&logs, &replays, &defs] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(defs.join("15_11_0.json"), r#"{"version":"t","types":[],"entities":[],"hooks":{},"players":{"player":{},"bot":{},"observer":{}}}"#).unwrap();
        let ship = "4279154384";
        std::fs::write(cfg.data.join("expected.json"), json!({ "data": { ship: { "average_damage_dealt": 50_000.0, "average_frags": 0.8, "win_rate": 50.0 } } }).to_string()).unwrap();

        let today = local_now()[..10].replace('-', "");
        let dd_mm_yyyy = format!("{}.{}.{}", &today[6..8], &today[4..6], &today[0..4]);
        let ids = ["120000", "122000", "124000"].map(|t| format!("{today}_{t}"));
        let dts = ["12:00:00", "12:20:00", "12:40:00"].map(|t| format!("{dd_mm_yyyy} {t}"));
        let fixture: Value = serde_json::from_str(include_str!("../../radar-core/tests/fixtures/recent_rows.json")).unwrap();
        let mut rows = String::new();
        for id in &ids {
            let mut r = fixture["rows"][0].clone();
            (r["id"], r["mode"], r["margin"]) = (json!(id), json!("pvp"), Value::Null);
            rows += &format!("{r}\n");
            std::fs::write(replays.join(format!("{id}_x.wowsreplay")), "").unwrap();
        }
        std::fs::write(cfg.data.join("recent.jsonl"), rows).unwrap();

        let mut players = cache::PlayerCache::load(Some(cfg.data.join("players.json")));
        let names = ["Player_01".to_string()];
        let plan = players.plan(game::Region::Asia, &names, fetch::Options::default(), cache::KEEP_SECS);
        let p = fetch::RawPlayer { account_id: Some("101".into()), status: fetch::Status::Ready, ..fetch::RawPlayer::new("Player_01") };
        players.store(game::Region::Asia, &plan, &[p], fetch::Options::default(), true);
        players.save().unwrap();

        let make_stream = |winner: i64, dmg: i64| -> Vec<u8> {
            let mut row = vec![json!(0); 550];
            (row[0], row[1], row[6], row[7], row[438]) = (json!(101), json!("Player_01"), json!(0), json!(4279154384u64), json!(dmg));
            let res = json!({
                "arenaUniqueID": 1,
                "accountDBID": 101,
                "commonList": [0, 0, 0, winner, 0, 0, 0, 0, 600],
                "playersPublicInfo": { "101": row }
            });
            let body = serde_json::to_vec(&res).unwrap();
            let mut payload = (body.len() as u32).to_le_bytes().to_vec();
            payload.extend_from_slice(&body);
            let mut pkt = Vec::new();
            pkt.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            pkt.extend_from_slice(&0u32.to_le_bytes());
            pkt.extend_from_slice(&600.0f32.to_le_bytes());
            pkt.extend_from_slice(&payload);
            pkt
        };

        let (id0, id1) = (ids[0].clone(), ids[1].clone());
        let (dt0, dt1, dt2) = (dts[0].clone(), dts[1].clone(), dts[2].clone());
        let read: Arc<Read> = Arc::new(move |file: &Path| {
            let s = file.to_string_lossy();
            let (dt, winner, dmg) = if s.contains(&id0) {
                (&dt0, 0, 100_000)
            } else if s.contains(&id1) {
                (&dt1, 1, 25_000)
            } else {
                (&dt2, 0, 50_000)
            };
            Ok((
                json!({
                    "vehicles": [{ "id": 1, "name": "Player_01", "relation": 0, "shipId": 4279154384u64 }],
                    "matchGroup": "pvp",
                    "playersPerTeam": 12,
                    "mapName": "spaces/46_Estuary",
                    "dateTime": dt,
                    "clientVersionFromXml": "15,11,0,1",
                    "clientVersionFromExe": "15,11,0,1"
                }),
                make_stream(winner, dmg),
            ))
        });

        let workers = std::thread::available_parallelism().map_or(1, |n| n.get() / 2).clamp(1, 4);
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let attempts = Arc::new(Mutex::new(HashMap::<String, usize>::new()));
        let battle2_sessions = Arc::new(Mutex::new(Vec::<seat::SessionStat>::new()));
        let (id0_f, id1_f, id2_f) = (ids[0].clone(), ids[1].clone(), ids[2].clone());
        let (dt2_f, barrier_f, attempts_f, sessions_f) = (dts[2].clone(), barrier.clone(), attempts.clone(), battle2_sessions.clone());

        let fill: Arc<Fill> = Arc::new(move |cfg: &Cfg, stage: &Path, job: Job| {
            let attempt = {
                let mut map = attempts_f.lock().unwrap();
                let n = map.entry(job.id.clone()).or_insert(0);
                *n += 1;
                *n
            };
            if job.id == id1_f {
                if workers >= 2 {
                    barrier_f.wait();
                }
                anyhow::bail!("simulated replay failure");
            }
            if job.id == id2_f {
                if workers >= 2 && attempt == 1 {
                    barrier_f.wait();
                }
                let expected = expected::cached(&cfg.data.join("expected.json")).unwrap_or_default();
                let sess = session_with_extra(&cfg.data.join("live-log"), &cfg.data.join("history-results.json"), &expected, &dt2_f, &job.extra_past);
                sessions_f.lock().unwrap().push(sess.get(101));
            }
            let _ = &id0_f;
            std::fs::create_dir_all(stage)?;
            let staged = stage.join(format!("{}.jsonl", job.id));
            let b = json!({
                "battle": {
                    "allies": { "players": [{ "account_id": "101", "ship": { "id": ship } }] },
                    "enemies": { "players": [] },
                    "win": { "margin": 0.6 },
                    "imported": true
                }
            });
            std::fs::write(&staged, format!("{b}\n"))?;
            Ok(Staged::File { path: staged, account: 101 })
        });

        let recent = Arc::new(Recent::open(store::Store::open(cfg.data.join("recent.jsonl"))));
        let (state, marker, status) = (Arc::new(Mutex::new(Served::default())), marker(&cfg.data), Arc::new(Status::default()));
        let (kick, kicked) = tokio::sync::mpsc::unbounded_channel();
        let task = tokio::spawn(run(cfg.clone(), recent, state, status.clone(), kicked, read, fill, None));
        kick.send(()).unwrap();
        until(|| status.done.load(Ordering::Relaxed) == 3 && !marker.exists()).await;
        task.abort();

        assert!(logs.join(format!("{}.jsonl", ids[0])).exists());
        assert!(!logs.join(format!("{}.jsonl", ids[1])).exists());
        assert!(logs.join(format!("{}.jsonl", ids[2])).exists());
        assert_eq!(status.last_json(), json!({ "filled": 2, "skipped": 1, "left": 0 }));

        let got = battle2_sessions.lock().unwrap();
        if workers >= 2 {
            assert_eq!(got.len(), 2, "battle 2 should run once speculatively and once redone after battle 1 fails: {got:?}");
            assert_eq!(got[0].n, 2, "speculative run should see battle 0 and battle 1: {got:?}");
        }
        let final_sess = *got.last().unwrap();
        assert_eq!(final_sess.n, 1, "redone battle must still include committed earlier battle 0 in its session");
        assert!((final_sess.wr - 1.0).abs() < 1e-9);
        assert!((final_sess.dmg - 1.0).abs() < 1e-9);
        std::fs::remove_dir_all(&cfg.data).unwrap();
    }

    #[tokio::test]
    #[ignore = "benchmarks sequential vs parallel import on local replays"]
    async fn parallel_import_matches_sequential_and_speeds_up_local_replays() {
        let local = PathBuf::from(std::env::var("LOCALAPPDATA").unwrap()).join("potato-radar");
        let models = crate::models_dir(&local);
        let mut replays = Vec::new();
        store::replays(Path::new(r"D:\World_of_Warships\replays"), &mut replays);
        replays.sort();
        // Pick up to 6 consecutive random replays whose players are all in the local player cache (no network calls)
        let mut raw_cache: Value = serde_json::from_slice(&std::fs::read(local.join("players.json")).unwrap()).unwrap();
        let now_secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        if let Some(obj) = raw_cache.as_object_mut() {
            for e in obj.values_mut() {
                e["at"] = json!(now_secs);
            }
        }
        let cache_bytes = serde_json::to_vec(&raw_cache).unwrap();
        let cached_check = cache::PlayerCache::load(Some(local.join("players.json")));
        let mut picked = Vec::new();
        for p in replays.into_iter().rev() {
            let Ok((arena_j, stream)) = replay::read(&p) else { continue };
            let Ok(arena) = arena::parse_arena_bytes(&serde_json::to_vec(&arena_j).unwrap()) else { continue };
            if !arena.recorded() || replay::results(&stream).is_none() {
                continue;
            }
            let names: Vec<String> = arena.vehicles.iter().map(|v| v.name.clone()).collect();
            let region = replay_region(&p, game::Region::Asia, arena.lesta(), "bench");
            if cached_check.plan(region, &names, fetch::Options::default(), u64::MAX).need_stats.iter().all(|n| !*n) {
                picked.push(p);
                if picked.len() == 6 {
                    break;
                }
            }
        }
        picked.reverse();
        assert!(picked.len() >= 2, "not enough cached local replays found");

        let setup = |tag: &str| {
            let data = std::env::temp_dir().join(format!("potato-radar-bench-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&data);
            std::fs::create_dir_all(data.join("live-log")).unwrap();
            std::fs::create_dir_all(data.join("replays")).unwrap();
            for f in ["expected.json", "ships-extra.json", "clans.json"] {
                if local.join(f).exists() {
                    std::fs::copy(local.join(f), data.join(f)).unwrap();
                }
            }
            std::fs::write(data.join("players.json"), &cache_bytes).unwrap();
            for p in &picked {
                std::fs::copy(p, data.join("replays").join(p.file_name().unwrap())).unwrap();
            }
            let recent = Arc::new(Recent::open(store::Store::open(data.join("recent.jsonl"))));
            let cfg = Arc::new(Cfg {
                data: data.clone(),
                models: models.clone(),
                region: game::Region::Asia,
                opts: fetch::Options::default(),
                personal: false,
                replays: vec![data.join("replays")],
                plans: Plans::load(Mode::NoApi).ok(),
                blame: Blame::load(),
                listing: Default::default(),
                view_busy: Default::default(),
            });
            (data, cfg, recent)
        };

        // Sequential baseline (prepare + run_through + commit one by one)
        let (seq_data, seq_cfg, seq_recent) = setup("seq");
        let t_seq = Instant::now();
        {
            let logs = seq_cfg.data.join("live-log");
            seq_recent.sync_now(&seq_cfg.replays, &logs);
            let clients = fetch::Clients::slow().unwrap();
            let read: Arc<Read> = Arc::new(|f: &Path| replay::read(f));
            let mut files = Vec::new();
            store::replays(&seq_cfg.replays[0], &mut files);
            files.sort();
            for f in files {
                let Some(id) = store::replay_id(f.file_name().unwrap().to_str().unwrap()).map(str::to_string) else { continue };
                if let Ok(Some(job)) = prepare(&seq_cfg, &clients, &id, &f, &read, true, None, None, None).await.map(Job::complete) {
                    if let Ok(Staged::File { path, account }) = fill(&seq_cfg, &seq_cfg.data.join("import-tmp").join(&id), job) {
                        let dest = logs.join(format!("{id}.jsonl"));
                        std::fs::rename(&path, &dest).unwrap();
                        seq_recent.relog(&id, log::facts(&dest, account));
                        history::list(&logs, &seq_cfg.replays, &seq_cfg.data.join("history-results.json"), &seq_cfg.models.join("defs"));
                    }
                }
            }
        }
        let seq_secs = t_seq.elapsed().as_secs_f64();

        // Parallel `once`
        let (par_data, par_cfg, par_recent) = setup("par");
        let t_par = Instant::now();
        let state = Mutex::new(Served::default());
        let status = Arc::new(Status::default());
        let read: Arc<Read> = Arc::new(|f: &Path| replay::read(f));
        let fill_fn: Arc<Fill> = Arc::new(fill);
        once(&par_cfg, &par_recent, &state, &status, 0, &read, &fill_fn).await.unwrap();
        let par_secs = t_par.elapsed().as_secs_f64();

        // Compare logs (strip non-deterministic/stake/imported differences if any; both are imported so compare seats + frames)
        let mut seq_logs: Vec<_> = std::fs::read_dir(seq_data.join("live-log")).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        let mut par_logs: Vec<_> = std::fs::read_dir(par_data.join("live-log")).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        seq_logs.sort();
        par_logs.sort();
        assert_eq!(seq_logs, par_logs);
        fn json_close(a: &Value, b: &Value) -> bool {
            match (a, b) {
                (Value::Number(x), Value::Number(y)) => {
                    if x == y {
                        return true;
                    }
                    if let (Some(xf), Some(yf)) = (x.as_f64(), y.as_f64()) {
                        return (xf - yf).abs() <= 1e-9 * xf.abs().max(yf.abs()).max(1.0);
                    }
                    false
                }
                (Value::Array(xs), Value::Array(ys)) => xs.len() == ys.len() && xs.iter().zip(ys).all(|(x, y)| json_close(x, y)),
                (Value::Object(xo), Value::Object(yo)) => {
                    fn keys(o: &serde_json::Map<String, Value>) -> std::collections::BTreeSet<&str> {
                        o.keys().map(String::as_str).filter(|k| *k != "stake").collect()
                    }
                    let (ka, kb) = (keys(xo), keys(yo));
                    ka == kb && ka.iter().all(|k| json_close(&xo[*k], &yo[*k]))
                }
                _ => a == b,
            }
        }
        for name in &seq_logs {
            let a = std::fs::read_to_string(seq_data.join("live-log").join(name)).unwrap();
            let b = std::fs::read_to_string(par_data.join("live-log").join(name)).unwrap();
            let lines_a: Vec<Value> = a.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
            let lines_b: Vec<Value> = b.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
            assert_eq!(lines_a.len(), lines_b.len(), "line count mismatch for {name}");
            assert_eq!(lines_a[0]["seats"]["session"], lines_b[0]["seats"]["session"], "session mismatch for {name}");
            assert!(lines_a.iter().zip(&lines_b).all(|(x, y)| json_close(x, y)), "log mismatch for {name}");
        }
        eprintln!("l02-10 benchmark ({} replays): sequential={seq_secs:.2}s, parallel={par_secs:.2}s, speedup={:.2}x", seq_logs.len(), seq_secs / par_secs.max(0.001));
        let _ = std::fs::remove_dir_all(&seq_data);
        let _ = std::fs::remove_dir_all(&par_data);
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
        let refused = prepare(&cfg, &clients, &ids[1], &file, &read(ids[1].clone()), true, None, None, None).await.map(|_| ()).unwrap_err();
        assert!(format!("{refused:#}").contains("没有客户端版本 14,9,0,1 的实体定义"), "{refused:#}");
        let file = cfg.replays[0].join(format!("{}_x.wowsreplay", ids[0]));
        let taken = prepare(&cfg, &clients, &ids[0], &file, &read(ids[1].clone()), true, None, None, None).await;
        assert!(taken.is_ok_and(|j| j.id == ids[0] && j.players.len() == 1 && j.missed.is_none()));
        assert_eq!(clients.vortex.started(), 0);
        std::fs::remove_dir_all(&cfg.data).unwrap();
    }

    #[tokio::test]
    async fn prepare_marks_key_bots_in_event_replay() {
        let (base_cfg, _, ids) = folder("key_bots");
        let cfg = Cfg {
            data: base_cfg.data.clone(),
            models: base_cfg.models.clone(),
            region: game::Region::Cn,
            opts: base_cfg.opts,
            personal: base_cfg.personal,
            replays: base_cfg.replays.clone(),
            plans: None,
            blame: None,
            listing: Default::default(),
            view_busy: Default::default(),
        };
        let mut cache = cache::PlayerCache::load(Some(cfg.data.join("players.json")));
        let names = ["Player_01".to_string()];
        let plan = cache.plan(game::Region::Cn, &names, fetch::Options::default(), cache::KEEP_SECS);
        let p = fetch::RawPlayer { account_id: Some("1".into()), status: fetch::Status::Ready, ..fetch::RawPlayer::new("Player_01") };
        cache.store(game::Region::Cn, &plan, &[p], fetch::Options::default(), true);
        cache.save().unwrap();

        let clients = fetch::Clients::slow().unwrap();
        let file = cfg.replays[0].join(format!("{}_x.wowsreplay", ids[0]));
        let read: Arc<Read> = Arc::new(|_| {
            Ok((
                json!({
                    "vehicles": [
                        { "id": 1, "name": "Player_01", "relation": 0, "shipId": 4279154384u64 },
                        { "id": 2, "name": "IDS_BER_TR_1", "relation": 2, "shipId": 4279154384u64 }
                    ],
                    "matchGroup": "event",
                    "playersPerTeam": 12,
                    "clientVersionFromXml": "15,11,0,1"
                }),
                Vec::new(),
            ))
        });
        let job = prepare(&cfg, &clients, &ids[0], &file, &read, false, None, None, None).await.unwrap();
        assert_eq!(job.players[0].status, fetch::Status::Ready);
        assert_eq!(job.players[1].status, fetch::Status::Bot);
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
        assert_eq!(replay_region(&eu, game::Region::Asia, false, "eu"), game::Region::Eu);
        assert_eq!(replay_region(&asia, game::Region::Eu, false, "asia"), game::Region::Asia);
        assert_eq!(replay_region(&none, game::Region::Na, false, "none"), game::Region::Na);
        assert_eq!(replay_region(&asia, game::Region::Cn, false, "cn"), game::Region::Cn);
        // a Lesta replay opened by a program watching China's client (it used to stay China) or with no id in its header
        assert_eq!(replay_region(&asia, game::Region::Cn, true, "lesta in cn"), game::Region::Ru);
        assert_eq!(replay_region(&none, game::Region::Asia, true, "lesta"), game::Region::Ru);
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
        live.capture();
        let mut want = Vec::new();
        for piece in pieces(&stream) {
            out.write_all(piece).unwrap();
            if let Poll::Line(line) = live.poll().unwrap() {
                want.push(line.to_string());
            }
        }
        let live_trace = live.take_trace(false).unwrap();
        drop((out, live));
        std::fs::remove_file(&grown).unwrap();

        let mut feed = LiveFeed::open(&arena, &view, &models, None, &expected_file, plan()).unwrap();
        feed.capture();
        let (got, interrupted) = lines(&mut feed, &stream, "test");
        assert!(!interrupted);
        assert!(live_trace == feed.take_trace(interrupted).unwrap(), "live and imported observations differ");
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
        let cfg = Cfg { data: data.clone(), models: crate::models_dir(&data), region: game::Region::Asia, opts: fetch::Options::default(), personal: false, replays: Vec::new(), plans: Plans::load(Mode::NoApi).ok(), blame: Blame::load(), listing: Default::default(), view_busy: Default::default() };
        let players = cache::PlayerCache::load(Some(data.join("players.json")));
        for file in std::fs::read_to_string(list).unwrap().lines().map(str::trim).filter(|l| !l.is_empty()).map(PathBuf::from) {
            let id = store::replay_id(file.file_name().unwrap().to_str().unwrap()).unwrap().to_string();
            let (arena, _) = replay::read(&file).unwrap();
            let arena = arena::parse_arena_bytes(&serde_json::to_vec(&arena).unwrap()).unwrap();
            let names: Vec<String> = arena.vehicles.iter().map(|v| v.name.clone()).collect();
            let job = Job { id: id.clone(), file, region: game::Region::Asia, players: players.plan(game::Region::Asia, &names, fetch::Options::default(), u64::MAX).players, full: None, missed: None, past: None, outcome: None, loaded: None, extra_past: Vec::new() };
            let started = Instant::now();
            match run_through(&cfg, &Path::new(&out).join(&id), job, true) {
                Ok(_) => eprintln!("{id}: {:.2}s", started.elapsed().as_secs_f64()),
                Err(e) => eprintln!("{id}: skipped, {e:#}"),
            }
        }
    }

    #[test]
    #[ignore = "RADAR_AGAIN_LIST: recorded battles and operations with settlements, no network"]
    fn research_again_rebuilds_the_same_labels_as_import() {
        let files = std::fs::read_to_string(std::env::var_os("RADAR_AGAIN_LIST").unwrap()).unwrap();
        let data = std::env::temp_dir().join(format!("radar-again-research-{}", std::process::id()));
        std::fs::create_dir(&data).unwrap();
        let cfg = Cfg {
            models: crate::models_dir(&radar_core::data::dir()), data, region: game::Region::Asia,
            opts: fetch::Options::default(), personal: false, replays: Vec::new(), plans: Plans::load(Mode::NoApi).ok(),
            blame: Blame::load(), listing: Default::default(), view_busy: Default::default(),
        };
        let (mut recorded, mut ops) = (0, 0);
        for file in files.lines().filter(|s| !s.is_empty()).map(PathBuf::from) {
            let id = store::replay_id(file.file_name().unwrap().to_str().unwrap()).unwrap();
            assert!(history::is_id(id));
            let (header, _) = replay::read(&file).unwrap();
            let arena = arena::parse_arena_bytes(&serde_json::to_vec(&header).unwrap()).unwrap();
            let make = |stage: &str| {
                let job = Job {
                    id: id.to_owned(), file: file.clone(), region: replay_region(&file, cfg.region, arena.lesta(), id),
                    players: arena.vehicles.iter().map(|v| fetch::RawPlayer::new(&v.name)).collect(),
                    full: None, missed: None, past: None, outcome: None, loaded: None, extra_past: Vec::new(),
                };
                let (staged, _) = run_through(&cfg, &cfg.data.join(stage), job, true).unwrap();
                let pack = radar_core::log_pack::pack(&std::fs::read(staged).unwrap()).unwrap();
                assert!(radar_core::seal::closed(&pack));
                assert!(radar_core::seal::seal(&pack).unwrap().as_bytes().len() <= 1 << 20);
                radar_core::research::read(&radar_core::log_pack::unpack(&pack).unwrap()).unwrap()
            };
            let again = make("again-tmp");
            assert_eq!(again["battle_meta"]["source_kind"], "again");
            assert_eq!(again["quality"]["result_source"], "commonList");
            if arena::operation(arena.match_group.as_deref()) {
                ops += 1;
            } else {
                let imported = make("import");
                assert_eq!(imported["battle_meta"]["source_kind"], "import");
                for field in ["roster", "ship_state", "combat_events", "results", "interactions"] {
                    assert!(imported[field] == again[field], "regenerated {field} differs");
                }
                recorded += 1;
            }
        }
        assert!(ops > 0 && recorded > 0);
        eprintln!("rebuilt {recorded} recorded and {ops} operations");
    }

    #[test]
    #[ignore = "RADAR_AGAIN_LIST: real replay of every upload mode plus Lesta, synthetic historical headers"]
    fn refresh_real_modes_without_network_or_old_predictions() {
        use radar_core::{log_pack, research, seal, upload};
        let files = std::fs::read_to_string(std::env::var_os("RADAR_AGAIN_LIST").unwrap()).unwrap();
        let cfg = Cfg {
            models: crate::models_dir(&radar_core::data::dir()), data: std::env::temp_dir().join("refresh-modes"),
            region: game::Region::Asia, opts: fetch::Options::default(), personal: false, replays: Vec::new(),
            plans: None, blame: None, listing: Default::default(), view_busy: Default::default(),
        };
        let mut seen = HashSet::new();
        for file in files.lines().filter(|s| !s.is_empty()).map(PathBuf::from) {
            let id = store::replay_id(file.file_name().unwrap().to_str().unwrap()).unwrap();
            let (header, stream) = replay::read(&file).unwrap();
            let arena = arena::parse_arena_bytes(&serde_json::to_vec(&header).unwrap()).unwrap();
            let region = replay_region(&file, cfg.region, arena.lesta(), id);
            let players = arena.vehicles.iter().map(|v| fetch::RawPlayer::new(&v.name)).collect();
            let battle = battle::build(&arena, region, players, &ships::Catalog::load_for(None, arena.lesta()), &Default::default());
            let mode = battle.mode.clone();
            let old = json!({"battle": battle}).to_string();
            let pack = crate::refresh_build::build(&cfg, &file, id, old.as_bytes(), std::slice::from_ref(&mode), || false)
                .unwrap().unwrap_or_else(|| panic!("no refresh for {mode} Lesta={}", arena.lesta()));
            assert!(seal::closed(&pack));
            let log = log_pack::unpack(&pack).unwrap();
            let data = research::read(&log).unwrap();
            let results = replay::results(&stream).or_else(|| research::operation_results(&stream)).unwrap();
            let labels = research::labels(&file, &header, &results, &data["roster"]).unwrap();
            assert!(data["results"] == labels["results"] && data["interactions"] == labels["interactions"]);
            assert_eq!(data["quality"]["stake_source"], "replay");
            seen.insert((mode, arena.lesta()));
        }
        for mode in upload::MODES {
            assert!(seen.contains(&(mode.to_owned(), false)));
        }
        assert!(seen.contains(&("pvp".to_owned(), true)));
    }

    #[test]
    #[ignore = "RADAR_REFRESH_LOGS, RADAR_REFRESH_REPLAYS: isolated historical packs and matching replay copies"]
    fn historical_pairs_preserve_old_players_and_only_send_closed_refreshes() {
        use radar_core::{log_pack, research, seal, upload};
        let dir = |var: &str| PathBuf::from(std::env::var_os(var).unwrap());
        let logs = dir("RADAR_REFRESH_LOGS");
        let replays = dir("RADAR_REFRESH_REPLAYS");
        let data = std::env::temp_dir().join(format!("refresh-pairs-{}", std::process::id()));
        let cfg = Cfg {
            models: crate::models_dir(&radar_core::data::dir()), data, region: game::Region::Asia,
            opts: fetch::Options::default(), personal: false, replays: vec![replays.clone()], plans: None,
            blame: None, listing: Default::default(), view_busy: Default::default(),
        };
        let modes = upload::MODES.map(str::to_owned);
        let (mut paired, mut reused, mut sizes, mut outcomes) = (0, 0, Vec::new(), 0);
        let mut skipped = Vec::new();
        let output = std::env::var_os("RADAR_REFRESH_SEALED").map(PathBuf::from);
        if let Some(dest) = &output { std::fs::create_dir(dest).unwrap(); }
        let head = |log: &[u8]| -> Value { serde_json::from_slice(log.split(|&b| b == b'\n').next().unwrap()).unwrap() };
        for file in std::fs::read_dir(replays).unwrap().map(|e| e.unwrap().path()) {
            let Some(id) = store::replay_id(file.file_name().unwrap().to_str().unwrap()) else { continue };
            let Some(old) = history::read_log(&logs, id) else { continue };
            paired += 1;
            let build = |m: &[String]| crate::refresh_build::build(&cfg, &file, id, &old, m, || false).unwrap();
            let Some(pack) = build(&modes) else { skipped.push(id.to_owned()); continue };
            let new = log_pack::unpack(&pack).unwrap();
            let (before, after) = (head(&old), head(&new));
            assert!(before["battle"] == after["battle"] && before.get("seats") == after.get("seats"), "historical inputs changed");
            assert_eq!(upload::battle_of(&before, 0), upload::battle_of(&after, 0));
            let data = research::read(&new).unwrap();
            assert_eq!(data["battle_meta"]["source_kind"], "history_refresh");
            assert_eq!(data["quality"]["input_source"], "legacy_head");
            if !data["results"].is_null() { outcomes += 1; }
            let fresh = seal::trail(&new).unwrap();
            assert!(!fresh.frames.is_empty() && fresh.closing.is_some());
            if let Ok(prior) = seal::trail(&old) {
                if prior.closing.is_some() {
                    assert!(fresh.closing == prior.closing && fresh.frames.len() == prior.frames.len());
                    for (a, b) in fresh.frames.iter().zip(prior.frames) {
                        assert!(a.frame.line_digest == b.frame.line_digest && a.stake == b.stake);
                    }
                    reused += 1;
                }
            }
            if sizes.is_empty() {
                assert!(build(&[]).is_none());
                assert!(crate::refresh_build::build(&cfg, &file, "20000101_000000", &old, &modes, || false).unwrap().is_none());
            }
            let sealed = upload::seal_for_upload(&pack).unwrap();
            if let Some(dest) = &output {
                use std::io::Write;
                let key = upload::battle_of(&after, 0).unwrap();
                let path = dest.join(format!("{}_{}_1.research1.seal", key.fingerprint, key.start));
                std::fs::File::create_new(path).unwrap().write_all(sealed.as_bytes()).unwrap();
            }
            sizes.push(sealed.as_bytes().len());
            assert!(sealed.as_bytes().len() <= 1 << 20);
        }
        sizes.sort_unstable();
        eprintln!("paired={paired} reused={reused} with_results={outcomes} refreshed={} skipped={skipped:?}", sizes.len());
        assert!(reused > 0 && reused < sizes.len() && outcomes > 0);
        eprintln!("sealed bytes median={} p95={} max={}", sizes[sizes.len()/2], sizes[sizes.len()*95/100], sizes.last().unwrap());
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
            let (lines, interrupted) = lines(&mut feed, &stream, &name);
            assert!(!interrupted);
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

    #[test]
    #[ignore = "release gate p20-13"]
    fn audit_p20_clan_playback_cannot_borrow_a_namesakes_history() {
        let (cfg, _, _) = folder("cw-id-collision");
        let id = "20261220_002934";
        let file = cfg.replays[0].join(format!("{id}_cw.wowsreplay"));
        let header = json!({"dateTime":"20.12.2026 00:29:34","matchGroup":"clan","clientVersionFromXml":"15,11,0,1",
            "vehicles":[{"id":1,"name":"Me","relation":0,"shipId":4279154384u64}]});
        std::fs::write(&file, make_replay(&header, None)).unwrap();
        let old = json!({"battle":{"date_time":header["dateTime"],"mode":"clan","region":"ASIA","allies":{"players":[
            {"name":"Me","account_id":"2000000002","status":"ready","is_self":true,"ship":{"id":"4279154384"}}]},"enemies":{"players":[]}}});
        let path = cfg.data.join("live-log").join(format!("{id}.jsonl"));
        std::fs::write(&path, old.to_string()).unwrap();
        let answer: Value = serde_json::from_str(&view(Some(&cfg), None, &file)).unwrap();
        assert!(answer["error"].is_string(), "unverified history on unfinished replay: {answer}");
        assert_eq!(std::fs::read_to_string(path).unwrap(), old.to_string());
    }

    #[test]
    fn cn_replay_view_sheet_follows_header_and_rejects_a_different_roster() {
        let (mut cfg, _, _) = folder("cn-id-collision");
        Arc::get_mut(&mut cfg).unwrap().region = game::Region::Cn;
        let wrong = "20261218_100000";
        let right = "20261220_002934";
        let file = cfg.replays[0].join(format!("{wrong}_renamed.wowsreplay"));
        let header = json!({"dateTime":"20.12.2026 00:29:34","matchGroup":"pvp","clientVersionFromXml":"15,11,0,1",
            "vehicles":[{"id":1,"name":"Me","relation":0,"shipId":4279154384u64}]});
        std::fs::write(&file, make_replay(&header, None)).unwrap();
        let logs = cfg.data.join("live-log");
        let write = |id: &str, who: &str, date: &str| {
            let old = json!({"battle":{"date_time":date,"mode":"pvp","region":"CN","allies":{"players":[
                {"name":who,"status":"ready","is_self":true,"ship":{"id":"4279154384"}}]},"enemies":{"players":[]}}});
            std::fs::write(logs.join(format!("{id}.jsonl")), old.to_string()).unwrap();
        };
        let open = || serde_json::from_str::<Value>(&view(Some(&cfg), None, &file)).unwrap();
        write(wrong, "Other", "18.12.2026 10:00:00");
        write(right, "Me", "20.12.2026 00:29:34");
        let answer = open();
        assert_eq!(answer["id"], right, "{answer}");
        assert_eq!(answer["dir"], json!(logs));
        write(right, "Other", "20.12.2026 00:29:34");
        assert!(open()["error"].is_string(), "same id, different roster, unfinished replay");
        write(right, "Me", "18.12.2026 10:00:00");
        assert!(open()["error"].is_string(), "same id, different header date");
    }

    #[test]
    fn cn_replay_view_keeps_ranked_equivalent_and_updates_failed_reason() {
        let (cfg, _, _) = folder("cn-replay-ranked");
        let arena = arena::parse_arena_bytes(br#"{"dateTime":"20.12.2026 00:29:34","matchGroup":"ranked","vehicles":[
            {"id":1,"name":"Me","relation":0,"shipId":4279154384},
            {"id":2,"name":"One","relation":2,"shipId":4279154384}]}"#).unwrap();
        let old = json!({"battle":{"region":"CN","date_time":arena.date_time,"mode":"ranked",
            "allies":{"players":[{"name":"Me","is_self":true,"ship":{"id":"4279154384"},"status":"unavailable",
                "ranked":{"eq":{"score":1234.5}},"score":1234.5,"score_band":4}]},
            "enemies":{"players":[{"name":"One","is_self":false,"ship":{"id":"4279154384"},"status":"unavailable","error":"名单还没读到"}]}}});
        let fixed = repaired_view(&cfg, old.to_string().as_bytes(), &arena, |_| Ok(vec![
            fetch::RawPlayer { status: fetch::Status::Ready, account_id: Some("7000000001".into()), ..fetch::RawPlayer::new("Me") },
            fetch::RawPlayer { error: Some("超时".into()), account_id: Some("7000000002".into()), ..fetch::RawPlayer::new("One") },
        ])).unwrap().unwrap();
        let head: Value = serde_json::from_slice(&fixed).unwrap();
        let ally = &head["battle"]["allies"]["players"][0];
        assert_eq!(ally["score"], 1234.5);
        assert_eq!(ally["score_band"], 4);
        assert_eq!(head["battle"]["allies"]["avg_score"], 1234.5);
        let enemy = &head["battle"]["enemies"]["players"][0];
        assert_eq!(enemy["account_id"], "7000000002");
        assert_eq!(enemy["error"], "超时");
    }

    #[test]
    fn cn_replay_view_repairs_only_failed_rows_and_keeps_the_frames() {
        let (cfg, _, _) = folder("cn-replay-view");
        let mut arena = arena::parse_arena_bytes(br#"{"dateTime":"20.12.2026 00:29:34","matchGroup":"pvp","vehicles":[
            {"id":1,"name":"Me","relation":0,"shipId":4279154384},
            {"id":2,"name":"One","relation":2,"shipId":4279154384},
            {"id":3,"name":"Two","relation":2,"shipId":4279154384}]}"#).unwrap();
        let row = |name: &str, id: Option<&str>, status: &str| json!({
            "name": name, "account_id": id, "ship": {"id":"4279154384","name":"Test","tier":9,"kind":"Cruiser","nation":"USA","stand_in":"123"}, "is_self": name == "Me", "status": status
        });
        let head = json!({"seats":[42], "battle":{"region":"CN", "date_time":arena.date_time, "mode":"pvp", "win":{"margin":0.6},
            "allies":{"players":[row("Me", Some("7000000001"), "ready")]},
            "enemies":{"players":[row("One", None, "unavailable"), row("Two", Some("7000000003"), "unavailable")]}}});
        let tail = "\n{\"live\":{\"sec\":10}}\n{\"live\":{\"settled\":true}}\n";
        let old = format!("{head}{tail}");
        let fixed = repaired_view(&cfg, old.as_bytes(), &arena, |missing| {
            assert_eq!(missing, &HashMap::from([("One".into(), None), ("Two".into(), Some(7000000003))]));
            Ok(vec![fetch::RawPlayer { status: fetch::Status::Ready, account_id: Some("7000000002".into()), ..fetch::RawPlayer::new("One") },
                fetch::RawPlayer { status: fetch::Status::Hidden, account_id: Some("7000000003".into()), ..fetch::RawPlayer::new("Two") }])
        }).unwrap().expect("missing rows should be retried");
        assert!(fixed.ends_with(tail.as_bytes()));
        let new: Value = serde_json::from_slice(fixed.split(|&b| b == b'\n').next().unwrap()).unwrap();
        assert_eq!(new["seats"], head["seats"]);
        assert_eq!(new["battle"]["win"], head["battle"]["win"]);
        assert_eq!(new["battle"]["allies"], head["battle"]["allies"]);
        let players = &new["battle"]["enemies"]["players"];
        assert_eq!(players[0]["account_id"], "7000000002");
        assert_eq!(players[0]["ship"], head["battle"]["enemies"]["players"][0]["ship"]);
        assert_eq!(players[1]["status"], "hidden");
        assert!(repaired_view(&cfg, &fixed, &arena, |_| panic!("complete")).unwrap().is_none());
        arena.vehicles[1].ship_id = "1".into();
        assert!(repaired_view(&cfg, old.as_bytes(), &arena, |_| panic!("wrong battle")).unwrap().is_none());
    }

    #[test]
    #[ignore = "needs the CN replay stream and definitions in docs/testing.md"]
    fn cn_replay_view_real_roster_repairs_a_copy_from_cache() {
        let fixtures = PathBuf::from(std::env::var_os("RADAR_MATCH_DIR").unwrap());
        let defs = PathBuf::from(std::env::var_os("RADAR_MATCH_DEFS").unwrap());
        let (cfg, _, _) = folder("cn-replay-cache");
        let mut cfg = Arc::try_unwrap(cfg).ok().unwrap();
        cfg.opts = fetch::Options::default();
        std::fs::copy(defs.join("15_11_0.json"), cfg.models.join("defs/15_11_0.json")).unwrap();
        let header: Value = serde_json::from_slice(&std::fs::read(fixtures.join("arena0")).unwrap()).unwrap();
        let arena = arena::parse_arena_bytes(&serde_json::to_vec(&header).unwrap()).unwrap();
        let raw = std::fs::read(fixtures.join("raw0")).unwrap();
        let ids = replay::accounts(live::Defs::load(&cfg.models.join("defs"), "15,11,0,1").unwrap(), &raw);
        let region = game::Region::Cn;
        let names: Vec<_> = arena.vehicles.iter().map(|v| v.name.clone()).collect();
        let mut cache = cache::PlayerCache::load(Some(cfg.data.join("players.json")));
        let plan = cache.plan(region, &names, cfg.opts, 0);
        let players: Vec<_> = names.iter().map(|name| fetch::RawPlayer {
            account_id: Some(ids[name].human.unwrap().to_string()), status: fetch::Status::Ready, ..fetch::RawPlayer::new(name)
        }).collect();
        cache.store(region, &plan, &players, cfg.opts, true);
        cache.save().unwrap();
        let catalog = ships::Catalog::load_for(None, false);
        let old = battle::build(&arena, region, names.iter().map(|n| fetch::RawPlayer::new(n)).collect(), &catalog, &Default::default());
        let bytes = format!("{}\n{{\"live\":{{\"sec\":10}}}}\n", json!({"battle":old, "seats":[42]}));
        let id = "20261205_181618";
        let file = cfg.data.join("live-log").join(format!("{id}.jsonl"));
        std::fs::write(&file, &bytes).unwrap();
        let cache_path = cfg.data.join("players.json");
        let cache_before = std::fs::read(&cache_path).unwrap();
        assert!(repair_history(&cfg, None, id, &header, &raw, bytes.as_bytes()).unwrap());
        assert_eq!(std::fs::read(cache_path).unwrap(), cache_before);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), bytes);
        let head = history::read_head(&cfg.data.join("replay-view"), REPAIRED_VIEW).unwrap();
        let count: usize = ["allies","enemies"].iter().map(|side| head["battle"][*side]["players"].as_array().unwrap().iter()
            .filter(|p| p["status"] == "ready" && p["account_id"].is_string()).count()).sum();
        assert_eq!(count, 24);
    }

    fn make_replay(arena: &Value, results: Option<&Value>) -> Vec<u8> {
        const EMPTY_STREAM: [u8; 8] = [0x77, 0x73, 0x6a, 0xe7, 0x42, 0xfc, 0xe1, 0x50];
        let arena_s = arena.to_string();
        let res_s = results.map(Value::to_string).unwrap_or_default();
        let mut out = vec![0x12, 0x32, 0x34, 0x11];
        out.extend_from_slice(&3u32.to_le_bytes());
        for b in [arena_s.as_bytes(), res_s.as_bytes(), b"7.123"] {
            out.extend_from_slice(&(b.len() as u32).to_le_bytes());
            out.extend_from_slice(b);
        }
        out.extend_from_slice(&8u32.to_le_bytes());
        out.extend_from_slice(&8u32.to_le_bytes());
        out.extend_from_slice(&EMPTY_STREAM);
        out
    }

    #[test]
    fn view_rejects_bad_date_time_and_stages_long_renamed_replay_short() {
        let (cfg, _, _) = folder("view_dt");
        let cfg = Arc::new(Cfg { ..Arc::try_unwrap(cfg).ok().unwrap() });
        let arena = |dt: &str| {
            json!({
                "vehicles": [{ "id": 1, "name": "Player_01", "relation": 0, "shipId": 4279154384u64 }],
                "matchGroup": "pvp",
                "playersPerTeam": 12,
                "dateTime": dt,
                "clientVersionFromXml": "26,12,0,1"
            })
        };
        for bad in ["CON", "", "01.01.2026 -1:00:00", "2026-12-18"] {
            let p = cfg.data.join("my.wowsreplay");
            std::fs::write(&p, make_replay(&arena(bad), None)).unwrap();
            let ans: Value = serde_json::from_str(&view(Some(&cfg), None, &p)).unwrap();
            assert!(ans["error"].as_str().is_some_and(|e| e.contains("录像里的对局时间看不懂")), "{bad}: {ans}");
            assert!(!cfg.data.join("replay-view-src").exists(), "{bad}");
        }
        let long_name = format!("{}.wowsreplay", "a".repeat(200));
        let long_path = cfg.data.join(long_name);
        std::fs::write(&long_path, make_replay(&arena("18.12.2026 10:00:00"), None)).unwrap();
        let ans: Value = serde_json::from_str(&view(Some(&cfg), None, &long_path)).unwrap();
        assert!(ans["error"].as_str().is_some_and(|e| e.contains("没有结算")), "{ans}");
        assert!(cfg.data.join("replay-view-src").join("20261218_100000_replay.wowsreplay").is_file());
        std::fs::remove_dir_all(&cfg.data).unwrap();
    }

    #[test]
    fn view_serializes_concurrent_calls_and_preserves_source_in_replay_view_src() {
        let (cfg, _, _) = folder("view_busy");
        let cfg = Arc::new(Cfg { ..Arc::try_unwrap(cfg).ok().unwrap() });
        let src_dir = cfg.data.join("replay-view-src");
        std::fs::create_dir_all(&src_dir).unwrap();
        let bytes = make_replay(
            &json!({
                "vehicles": [{ "id": 1, "name": "Player_01", "relation": 0, "shipId": 4279154384u64 }],
                "matchGroup": "pvp",
                "playersPerTeam": 12,
                "dateTime": "18.12.2026 10:00:00",
                "clientVersionFromXml": "26,12,0,1"
            }),
            None,
        );
        let src = src_dir.join("renamed.wowsreplay");
        std::fs::write(&src, &bytes).unwrap();

        let held = cfg.view_busy.lock().unwrap();
        let busy_ans: Value = serde_json::from_str(&view(Some(&cfg), None, &src)).unwrap();
        assert_eq!(busy_ans["error"], "上一次回放还在准备");
        drop(held);

        let cfg_p = cfg.clone();
        let _ = std::thread::spawn(move || {
            let _g = cfg_p.view_busy.lock().unwrap();
            panic!("simulated view panic");
        })
        .join();
        let self_ans: Value = serde_json::from_str(&view(Some(&cfg), None, &src)).unwrap();
        assert_ne!(self_ans["error"], "上一次回放还在准备");
        assert!(self_ans["error"].as_str().is_some_and(|e| e.contains("临时目录")), "{self_ans}");
        assert_eq!(std::fs::read(&src).unwrap(), bytes);
        std::fs::remove_dir_all(&cfg.data).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn view_refuses_junction_at_replay_view_and_replay_view_src() {
        let (cfg, _, _) = folder("view_junc");
        let cfg = Arc::new(Cfg { ..Arc::try_unwrap(cfg).ok().unwrap() });
        std::fs::write(cfg.models.join("defs").join("26_12_0.json"), r#"{"version":"t","types":[],"entities":[],"hooks":{},"players":{"player":{},"bot":{},"observer":{}}}"#).unwrap();
        let outside = cfg.data.with_file_name(format!("{}-outside", cfg.data.file_name().unwrap().to_string_lossy()));
        let _ = std::fs::remove_dir_all(&outside);
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("keep.txt"), b"keep").unwrap();

        let mut row = vec![json!(0); 550];
        (row[0], row[1], row[6], row[7], row[438]) = (json!(1), json!("Player_01"), json!(0), json!(4279154384u64), json!(10000));
        let res = json!({
            "arenaUniqueID": 1,
            "accountDBID": 1,
            "commonList": [0, 0, 0, 0, 0, 0, 0, 0, 600],
            "playersPublicInfo": { "1": row }
        });
        let arena = json!({
            "vehicles": [{ "id": 1, "name": "Player_01", "relation": 0, "shipId": 4279154384u64 }],
            "matchGroup": "pvp",
            "playersPerTeam": 12,
            "mapName": "spaces/46_Estuary",
            "dateTime": "18.12.2026 10:00:00",
            "clientVersionFromXml": "26,12,0,1"
        });
        let finished = cfg.data.join("20261218_100000_x.wowsreplay");
        std::fs::write(&finished, make_replay(&arena, Some(&res))).unwrap();

        let rv = cfg.data.join("replay-view");
        radar_core::own::junction(&rv, &outside).unwrap();
        let ans: Value = serde_json::from_str(&view(Some(&cfg), None, &finished)).unwrap();
        assert!(ans["error"].is_string(), "{ans}");
        assert!(outside.join("keep.txt").is_file());
        assert!(!outside.join("20261218_100000.jsonl").exists());
        assert!(!radar_core::own::absent(&rv));

        let job = Job {
            id: "20261218_100000".into(),
            file: finished.clone(),
            region: game::Region::Asia,
            players: vec![fetch::RawPlayer { account_id: Some("1".into()), status: fetch::Status::Ready, ..fetch::RawPlayer::new("Player_01") }],
            full: None,
            missed: None,
            past: None,
            outcome: None,
            loaded: None,
            extra_past: Vec::new(),
        };
        assert!(run_through(&cfg, &rv, job, true).is_err());
        assert!(outside.join("keep.txt").is_file());
        assert!(!outside.join("20261218_100000.jsonl").exists());

        let renamed = cfg.data.join("renamed.wowsreplay");
        std::fs::write(&renamed, make_replay(&arena, Some(&res))).unwrap();
        let rv_src = cfg.data.join("replay-view-src");
        radar_core::own::junction(&rv_src, &outside).unwrap();
        let ans2: Value = serde_json::from_str(&view(Some(&cfg), None, &renamed)).unwrap();
        assert!(ans2["error"].is_string(), "{ans2}");
        assert!(outside.join("keep.txt").is_file());
        assert!(!outside.join("20261218_100000_replay.wowsreplay").exists());
        assert!(!radar_core::own::absent(&rv_src));

        let _ = std::fs::remove_dir_all(&outside);
        std::fs::remove_dir_all(&cfg.data).unwrap();
    }

    #[test]
    fn past_battle_clamps_extreme_duration_without_overflow() {
        let arena_json = json!({
            "vehicles": [{ "id": 1, "name": "Player_01", "relation": 0, "shipId": 4279154384u64 }],
            "matchGroup": "pvp",
            "playersPerTeam": 12,
            "clientVersionFromExe": "15,11,0,1"
        });
        let arena = arena::parse_arena_bytes(&serde_json::to_vec(&arena_json).unwrap()).unwrap();
        let players = vec![fetch::RawPlayer { account_id: Some("101".into()), status: fetch::Status::Ready, ..fetch::RawPlayer::new("Player_01") }];
        let stream_with_dur = |dur_json: Value| -> Vec<u8> {
            let mut row = vec![json!(0); 550];
            (row[0], row[1], row[6], row[7], row[438]) = (json!(101), json!("Player_01"), json!(0), json!(4279154384u64), json!(50000));
            let res = json!({
                "arenaUniqueID": 1,
                "accountDBID": 101,
                "commonList": [0, 0, 0, 0, 0, 0, 0, 0, dur_json],
                "playersPublicInfo": { "101": row }
            });
            let body = serde_json::to_vec(&res).unwrap();
            let mut payload = (body.len() as u32).to_le_bytes().to_vec();
            payload.extend_from_slice(&body);
            let mut pkt = Vec::new();
            pkt.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            pkt.extend_from_slice(&0u32.to_le_bytes());
            pkt.extend_from_slice(&600.0f32.to_le_bytes());
            pkt.extend_from_slice(&payload);
            pkt
        };
        let start = history::parse_battle_time("20261218_100000").unwrap();
        for extreme in [json!(u64::MAX), json!(1e20), json!(i64::MAX)] {
            let pb = past_battle("20261218_100000", &arena_json, &arena, &stream_with_dur(extreme), &players).unwrap();
            assert_eq!(pb.end_secs, start + 86_400);
        }
        let normal = past_battle("20261218_100000", &arena_json, &arena, &stream_with_dur(json!(600)), &players).unwrap();
        assert_eq!(normal.end_secs, start + 600);
        let zero = past_battle("20261218_100000", &arena_json, &arena, &stream_with_dur(json!(0)), &players).unwrap();
        assert_eq!(zero.end_secs, start + 900);
    }

    fn finished_lesta_replay_bytes() -> Vec<u8> {
        let mut row = vec![json!(0); 550];
        (row[0], row[1], row[6], row[7], row[438]) = (json!(1), json!("Player_01"), json!(0), json!(4279154384u64), json!(10000));
        let res = json!({
            "arenaUniqueID": 1,
            "accountDBID": 1,
            "commonList": [0, 0, 0, 0, 0, 0, 0, 0, 600],
            "playersPublicInfo": { "1": row }
        });
        let arena = json!({
            "vehicles": [{ "id": 1, "name": "Player_01", "relation": 0, "shipId": 4279154384u64 }],
            "matchGroup": "pvp",
            "playersPerTeam": 12,
            "mapName": "spaces/46_Estuary",
            "dateTime": "18.12.2026 10:00:00",
            "clientVersionFromXml": "26,12,0,1"
        });
        make_replay(&arena, Some(&res))
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn once_and_commit_refuse_junction_at_live_log() {
        let (cfg, _recent, _) = folder("once_junc");
        let _ = std::fs::remove_dir_all(&cfg.data);
        let (logs, replays, defs) = (cfg.data.join("live-log"), cfg.replays[0].clone(), cfg.models.join("defs"));
        std::fs::create_dir_all(&replays).unwrap();
        std::fs::create_dir_all(&defs).unwrap();
        std::fs::write(defs.join("26_12_0.json"), r#"{"version":"t","types":[],"entities":[],"hooks":{},"players":{"player":{},"bot":{},"observer":{}}}"#).unwrap();

        let outside = cfg.data.with_file_name(format!("{}-outside", cfg.data.file_name().unwrap().to_string_lossy()));
        let _ = std::fs::remove_dir_all(&outside);
        std::fs::create_dir_all(&outside).unwrap();

        let mut players = cache::PlayerCache::load(Some(cfg.data.join("players.json")));
        let names = ["Player_01".to_string()];
        let plan = players.plan(game::Region::Asia, &names, fetch::Options::default(), cache::KEEP_SECS);
        let p = fetch::RawPlayer { account_id: Some("1".into()), status: fetch::Status::Ready, ..fetch::RawPlayer::new("Player_01") };
        players.store(game::Region::Asia, &plan, &[p], fetch::Options::default(), true);
        players.save().unwrap();

        std::fs::write(replays.join("20261218_100000_x.wowsreplay"), finished_lesta_replay_bytes()).unwrap();
        let fixture: Value = serde_json::from_str(include_str!("../../radar-core/tests/fixtures/recent_rows.json")).unwrap();
        let mut r = fixture["rows"][0].clone();
        (r["id"], r["mode"], r["margin"]) = (json!("20261218_100000"), json!("pvp"), Value::Null);
        std::fs::write(cfg.data.join("recent.jsonl"), format!("{r}\n")).unwrap();
        radar_core::own::junction(&logs, &outside).unwrap();

        let recent = Arc::new(Recent::open(store::Store::open(cfg.data.join("recent.jsonl"))));
        let (state, status) = (Mutex::new(Served::default()), Arc::new(Status::default()));
        let read_fn: Arc<Read> = Arc::new(|f: &Path| replay::read(f));
        let fill_fn: Arc<Fill> = Arc::new(fill);

        assert!(once(&cfg, &recent, &state, &status, 0, &read_fn, &fill_fn).await.is_err());
        assert!(std::fs::read_dir(&outside).unwrap().next().is_none(), "outside folder must stay empty when live-log is a junction");
        assert!(!radar_core::own::absent(&logs));

        // Direct commit_log check: junction at logs, then junction at dest
        let staged = cfg.data.join("staged.jsonl");
        std::fs::write(&staged, "{\"battle\":{}}\n").unwrap();
        assert!(commit_log(&logs, &staged, &logs.join("20261218_100000.jsonl"), 1).is_err());
        assert!(std::fs::read_dir(&outside).unwrap().next().is_none());

        std::fs::remove_dir(&logs).unwrap();
        std::fs::create_dir_all(&logs).unwrap();
        let dest_junc = logs.join("20261218_100000.jsonl");
        radar_core::own::junction(&dest_junc, &outside).unwrap();
        assert!(commit_log(&logs, &staged, &dest_junc, 1).is_err());
        assert!(std::fs::read_dir(&outside).unwrap().next().is_none());
        std::fs::remove_dir(&dest_junc).unwrap();
        // a log that came meanwhile, either form, is kept: never replaced by the import's
        for theirs in ["20261218_100000.jsonl", "20261218_100000.pack"] {
            std::fs::write(logs.join(theirs), "theirs").unwrap();
            assert!(commit_log(&logs, &staged, &logs.join("20261218_100000.jsonl"), 1).is_ok());
            assert_eq!(std::fs::read_to_string(logs.join(theirs)).unwrap(), "theirs");
            assert!(staged.is_file() && (theirs.ends_with(".jsonl") || radar_core::own::absent(&logs.join("20261218_100000.jsonl"))));
            std::fs::remove_file(logs.join(theirs)).unwrap();
        }
        let _ = std::fs::remove_file(&staged);

        // Sanity: with a real live-log folder, the same import succeeds and writes the log
        assert_eq!(once(&cfg, &recent, &state, &status, 0, &read_fn, &fill_fn).await.unwrap(), 0);
        assert!(logs.join("20261218_100000.jsonl").is_file());

        let _ = std::fs::remove_dir_all(&outside);
        let _ = std::fs::remove_dir_all(&cfg.data);
    }

    #[test]
    fn view_preserves_renamed_replay_in_replay_view() {
        let (cfg, _, _) = folder("view_preserve_rv");
        let cfg = Arc::new(Cfg { ..Arc::try_unwrap(cfg).ok().unwrap() });
        std::fs::write(cfg.models.join("defs").join("26_12_0.json"), r#"{"version":"t","types":[],"entities":[],"hooks":{},"players":{"player":{},"bot":{},"observer":{}}}"#).unwrap();

        let rv = cfg.data.join("replay-view");
        std::fs::create_dir_all(&rv).unwrap();
        let src = rv.join("my_game.wowsreplay");
        let bytes = finished_lesta_replay_bytes();
        std::fs::write(&src, &bytes).unwrap();

        let ans: Value = serde_json::from_str(&view(Some(&cfg), None, &src)).unwrap();
        assert!(ans["error"].as_str().is_some_and(|e| e.contains("临时目录")), "{ans}");
        assert_eq!(std::fs::read(&src).unwrap(), bytes, "renamed replay in replay-view must not be deleted");
        assert!(radar_core::own::absent(&cfg.data.join("replay-view-src")));

        let _ = std::fs::remove_dir_all(&cfg.data);
    }

    #[cfg(windows)]
    #[test]
    fn only_a_plain_marker_resumes_an_import() {
        let data = std::env::temp_dir().join(format!("potato-radar-import-marker-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(data.join("elsewhere")).unwrap();
        assert!(!resumes(&data));
        radar_core::own::junction(&marker(&data), &data.join("elsewhere")).unwrap();
        let linked = resumes(&data);
        std::fs::remove_dir(marker(&data)).unwrap();
        std::fs::write(marker(&data), "{}").unwrap();
        let plain = resumes(&data);
        let _ = std::fs::remove_dir_all(&data);
        assert!(!linked && plain);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn import_tmp_and_again_tmp_junctions_are_not_emptied() {
        let (cfg, _recent, _) = folder("tmp_junc");
        let _ = std::fs::remove_dir_all(&cfg.data);
        let (logs, replays, defs) = (cfg.data.join("live-log"), cfg.replays[0].clone(), cfg.models.join("defs"));
        for dir in [&logs, &replays, &defs] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(defs.join("26_12_0.json"), r#"{"version":"t","types":[],"entities":[],"hooks":{},"players":{"player":{},"bot":{},"observer":{}}}"#).unwrap();

        let mut players = cache::PlayerCache::load(Some(cfg.data.join("players.json")));
        let names = ["Player_01".to_string()];
        let plan = players.plan(game::Region::Asia, &names, fetch::Options::default(), cache::KEEP_SECS);
        let p = fetch::RawPlayer { account_id: Some("1".into()), status: fetch::Status::Ready, ..fetch::RawPlayer::new("Player_01") };
        players.store(game::Region::Asia, &plan, &[p], fetch::Options::default(), true);
        players.save().unwrap();

        std::fs::write(replays.join("20261218_100000_x.wowsreplay"), finished_lesta_replay_bytes()).unwrap();
        let fixture: Value = serde_json::from_str(include_str!("../../radar-core/tests/fixtures/recent_rows.json")).unwrap();
        let mut r = fixture["rows"][0].clone();
        (r["id"], r["mode"], r["margin"]) = (json!("20261218_100000"), json!("pvp"), Value::Null);
        std::fs::write(cfg.data.join("recent.jsonl"), format!("{r}\n")).unwrap();
        let outside = cfg.data.with_file_name(format!("{}-outside", cfg.data.file_name().unwrap().to_string_lossy()));
        let _ = std::fs::remove_dir_all(&outside);
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("keep.txt"), b"keep").unwrap();

        let import_tmp = cfg.data.join("import-tmp");
        radar_core::own::junction(&import_tmp, &outside).unwrap();
        let recent = Arc::new(Recent::open(store::Store::open(cfg.data.join("recent.jsonl"))));
        let (state, status) = (Mutex::new(Served::default()), Arc::new(Status::default()));
        let read_fn: Arc<Read> = Arc::new(|f: &Path| replay::read(f));
        let fill_fn: Arc<Fill> = Arc::new(fill);
        assert!(once(&cfg, &recent, &state, &status, 0, &read_fn, &fill_fn).await.is_err());
        assert_eq!(std::fs::read(outside.join("keep.txt")).unwrap(), b"keep");
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 1);
        assert!(!radar_core::own::absent(&import_tmp));
        std::fs::remove_dir(&import_tmp).unwrap();

        let again_tmp = cfg.data.join("again-tmp");
        radar_core::own::junction(&again_tmp, &outside).unwrap();
        assert!(again(&cfg, "20261218_100000").await.is_none());
        assert_eq!(std::fs::read(outside.join("keep.txt")).unwrap(), b"keep");
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 1);
        assert!(!radar_core::own::absent(&again_tmp));
        std::fs::remove_dir(&again_tmp).unwrap();

        // Sanity: without the junction, `again` succeeds and returns a packed log
        assert!(again(&cfg, "20261218_100000").await.is_some_and(|b| !b.is_empty()));

        let _ = std::fs::remove_dir_all(&outside);
        let _ = std::fs::remove_dir_all(&cfg.data);
    }

    #[tokio::test]
    async fn once_reloads_shared_cache_after_fetching_pause() {
        let (cfg, _recent, _) = folder("fetching_pause_reload");
        let _ = std::fs::remove_dir_all(&cfg.data);
        let (logs, replays, defs) = (cfg.data.join("live-log"), cfg.replays[0].clone(), cfg.models.join("defs"));
        for dir in [&logs, &replays, &defs] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(defs.join("15_11_0.json"), r#"{"version":"t","types":[],"entities":[],"hooks":{},"players":{"player":{},"bot":{},"observer":{}}}"#).unwrap();

        let today = local_now()[..10].replace('-', "");
        let ids = ["100000", "102000"].map(|t| format!("{today}_{t}"));
        let fixture: Value = serde_json::from_str(include_str!("../../radar-core/tests/fixtures/recent_rows.json")).unwrap();
        let mut rows = String::new();
        for id in &ids {
            let mut r = fixture["rows"][0].clone();
            (r["id"], r["mode"], r["margin"]) = (json!(id), json!("pvp"), Value::Null);
            rows += &format!("{r}\n");
            std::fs::write(replays.join(format!("{id}_x.wowsreplay")), "").unwrap();
        }
        std::fs::write(cfg.data.join("recent.jsonl"), rows).unwrap();

        let players_path = cfg.data.join("players.json");
        let mut initial = cache::PlayerCache::load(Some(players_path.clone()));
        let names = ["Player_01".to_string()];
        let plan = initial.plan(game::Region::Asia, &names, fetch::Options::default(), cache::KEEP_SECS);
        let p = fetch::RawPlayer { account_id: Some("101".into()), status: fetch::Status::Ready, ..fetch::RawPlayer::new("Player_01") };
        initial.store(game::Region::Asia, &plan, &[p], fetch::Options::default(), true);
        initial.save().unwrap();
        let initial_at = serde_json::from_slice::<Value>(&std::fs::read(&players_path).unwrap()).unwrap()["asia:player_01"]["at"].as_u64().unwrap();

        let recent = Arc::new(Recent::open(store::Store::open(cfg.data.join("recent.jsonl"))));
        let state = Arc::new(Mutex::new(Served::default()));
        let status = Arc::new(Status::default());

        let (id0_r, state_r) = (ids[0].clone(), state.clone());
        let read_fn: Arc<Read> = Arc::new(move |file: &Path| {
            // Flip `fetching = true` during battle 0's read so `once` pauses before battle 1 after populating `shared_cache`.
            if file.to_string_lossy().contains(&id0_r) {
                state_r.lock().unwrap().fetching = true;
            }
            Ok((
                json!({
                    "vehicles": [{ "id": 1, "name": "Player_01", "relation": 0, "shipId": 4279154384u64 }],
                    "matchGroup": "pvp",
                    "playersPerTeam": 12,
                    "mapName": "spaces/46_Estuary",
                    "clientVersionFromXml": "15,11,0,1"
                }),
                Vec::new(),
            ))
        });

        let seen = Arc::new(Mutex::new(HashMap::<String, (Option<i64>, Option<u64>, Option<i64>)>::new()));
        let (id0_f, state_f, seen_f, players_path_f) = (ids[0].clone(), state.clone(), seen.clone(), players_path.clone());
        let fill_fn: Arc<Fill> = Arc::new(move |cfg: &Cfg, _: &Path, job: Job| {
            let p0 = &job.players[0];
            seen_f.lock().unwrap().insert(
                job.id.clone(),
                (p0.karma, p0.deep.as_ref().map(|d| d.pvp_battles), p0.clan.as_ref().and_then(|c| c.clan_id)),
            );
            if job.id == id0_f {
                // Simulate concurrent `one_battle::keep` upgrading extras in place at the same timestamp `initial_at`.
                let full_opts = fetch::Options { karma: true, yuyuko: true, mode: Mode::Full };
                let mut live_cache = cache::PlayerCache::load(Some(players_path_f.clone()));
                let live_plan = live_cache.plan(game::Region::Asia, &["Player_01".to_string()], full_opts, cache::KEEP_SECS);
                let mut live_players = live_plan.players.clone();
                live_players[0].apply(fetch::Update::ExtrasFull {
                    karma: Some(77),
                    recent: None,
                    deep: Some(fetch::DeepStats { has_pvp: true, pvp_battles: 321, ..Default::default() }),
                    deep_refresh: None,
                    clan: Some(fetch::PlayerClan { clan_id: Some(42), tag: Some("TAG".into()), role: None, joined_at: None }),
                });
                live_cache.store(game::Region::Asia, &live_plan, &live_players, full_opts, true);
                live_cache.merge_save().unwrap();
                state_f.lock().unwrap().fetching = false;
            }
            let path = cfg.data.join("live-log").join(format!("{}.jsonl", job.id));
            writeln!(std::fs::File::create(&path)?, "{{\"battle\":{{\"win\":{{\"margin\":0.6}},\"imported\":true}}}}")?;
            Ok(Staged::Done(log::facts(&path, 101)))
        });

        assert_eq!(once(&cfg, &recent, &state, &status, 0, &read_fn, &fill_fn).await.unwrap(), 0);
        let got = seen.lock().unwrap();
        assert_eq!(got[&ids[0]], (None, None, None), "battle 0 should see pre-upgrade cache");
        assert_eq!(got[&ids[1]], (Some(77), Some(321), Some(42)), "battle 1 after fetching pause must reload disk upgrades");

        let on_disk: Value = serde_json::from_slice(&std::fs::read(&players_path).unwrap()).unwrap();
        assert_eq!(on_disk["asia:player_01"]["at"], json!(initial_at));
        assert_eq!(on_disk["asia:player_01"]["karma"], json!(true));
        assert_eq!(on_disk["asia:player_01"]["full"], json!(true));
        assert_eq!(on_disk["asia:player_01"]["player"]["karma"], json!(77));
        assert_eq!(on_disk["asia:player_01"]["player"]["clan"]["clan_id"], json!(42));
        std::fs::remove_dir_all(&cfg.data).unwrap();
    }

    #[tokio::test]
    async fn commit_one_redo_flushes_shared_cache_before_prepare() {
        let (cfg, _recent, _) = folder("redo_flush_cache");
        let _ = std::fs::remove_dir_all(&cfg.data);
        let (logs, replays, defs) = (cfg.data.join("live-log"), cfg.replays[0].clone(), cfg.models.join("defs"));
        for dir in [&logs, &replays, &defs] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(defs.join("15_11_0.json"), r#"{"version":"t","types":[],"entities":[],"hooks":{},"players":{"player":{},"bot":{},"observer":{}}}"#).unwrap();
        let ship = "4279154384";
        std::fs::write(cfg.data.join("expected.json"), json!({ "data": { ship: { "average_damage_dealt": 50_000.0, "average_frags": 0.8, "win_rate": 50.0 } } }).to_string()).unwrap();

        let today = local_now()[..10].replace('-', "");
        let dd_mm_yyyy = format!("{}.{}.{}", &today[6..8], &today[4..6], &today[0..4]);
        let ids = ["120000", "122000", "124000", "130000", "132000"].map(|t| format!("{today}_{t}"));
        let dts = ["12:00:00", "12:20:00", "12:40:00", "13:00:00", "13:20:00"].map(|t| format!("{dd_mm_yyyy} {t}"));
        let fixture: Value = serde_json::from_str(include_str!("../../radar-core/tests/fixtures/recent_rows.json")).unwrap();
        let mut rows = String::new();
        for id in &ids {
            let mut r = fixture["rows"][0].clone();
            (r["id"], r["mode"], r["margin"]) = (json!(id), json!("pvp"), Value::Null);
            rows += &format!("{r}\n");
            std::fs::write(replays.join(format!("{id}_x.wowsreplay")), "").unwrap();
        }
        std::fs::write(cfg.data.join("recent.jsonl"), rows).unwrap();

        // Seed players.json with `Player_01` plus an expired sentinel whose pruning proves `flush_cache()` ran to disk.
        let players_path = cfg.data.join("players.json");
        let now_secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        let p_valid = fetch::RawPlayer { account_id: Some("101".into()), status: fetch::Status::Ready, ..fetch::RawPlayer::new("Player_01") };
        let p_old = fetch::RawPlayer { account_id: Some("999".into()), status: fetch::Status::Ready, ..fetch::RawPlayer::new("ExpiredSentinel") };
        std::fs::write(
            &players_path,
            serde_json::to_vec(&json!({
                "asia:player_01": { "at": now_secs, "karma": false, "yuyuko": false, "full": false, "player": p_valid },
                "asia:expiredsentinel": { "at": 1, "karma": false, "yuyuko": false, "full": false, "player": p_old }
            }))
            .unwrap(),
        )
        .unwrap();

        let make_stream = |winner: i64, dmg: i64| -> Vec<u8> {
            let mut row = vec![json!(0); 550];
            (row[0], row[1], row[6], row[7], row[438]) = (json!(101), json!("Player_01"), json!(0), json!(4279154384u64), json!(dmg));
            let res = json!({
                "arenaUniqueID": 1,
                "accountDBID": 101,
                "commonList": [0, 0, 0, winner, 0, 0, 0, 0, 600],
                "playersPublicInfo": { "101": row }
            });
            let body = serde_json::to_vec(&res).unwrap();
            let mut payload = (body.len() as u32).to_le_bytes().to_vec();
            payload.extend_from_slice(&body);
            let mut pkt = Vec::new();
            pkt.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            pkt.extend_from_slice(&0u32.to_le_bytes());
            pkt.extend_from_slice(&600.0f32.to_le_bytes());
            pkt.extend_from_slice(&payload);
            pkt
        };

        let workers = std::thread::available_parallelism().map_or(1, |n| n.get() / 2).clamp(1, 4);
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let first_three_done = Arc::new(AtomicUsize::new(0));
        let sentinel_at_id2_reads = Arc::new(Mutex::new(Vec::<bool>::new()));

        let (ids_r, dts_r, players_path_r, done_r, sentinel_r) = (
            ids.clone(),
            dts.clone(),
            players_path.clone(),
            first_three_done.clone(),
            sentinel_at_id2_reads.clone(),
        );
        let read_fn: Arc<Read> = Arc::new(move |file: &Path| {
            let s = file.to_string_lossy();
            let idx = ids_r.iter().position(|id| s.contains(id.as_str())).unwrap();
            if idx == 3 && workers >= 2 {
                // Wait until battles 0..2 finished `fill` so `drain_ready` triggers battle 2's redo while `dirty_cache < 10`.
                let deadline = Instant::now() + Duration::from_secs(5);
                while done_r.load(Ordering::Acquire) < 3 && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(10));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            if idx == 2 {
                let disk: Value = serde_json::from_slice(&std::fs::read(&players_path_r).unwrap()).unwrap();
                sentinel_r.lock().unwrap().push(disk.get("asia:expiredsentinel").is_some());
            }
            Ok((
                json!({
                    "vehicles": [{ "id": 1, "name": "Player_01", "relation": 0, "shipId": 4279154384u64 }],
                    "matchGroup": "pvp",
                    "playersPerTeam": 12,
                    "mapName": "spaces/46_Estuary",
                    "dateTime": dts_r[idx],
                    "clientVersionFromXml": "15,11,0,1",
                    "clientVersionFromExe": "15,11,0,1"
                }),
                make_stream(0, 50_000),
            ))
        });

        let attempts = Arc::new(Mutex::new(HashMap::<String, usize>::new()));
        let (id0_f, id1_f, id2_f) = (ids[0].clone(), ids[1].clone(), ids[2].clone());
        let (barrier_f, attempts_f, done_f) = (barrier.clone(), attempts.clone(), first_three_done.clone());
        let fill_fn: Arc<Fill> = Arc::new(move |_: &Cfg, stage: &Path, job: Job| {
            let attempt = {
                let mut map = attempts_f.lock().unwrap();
                let n = map.entry(job.id.clone()).or_insert(0);
                *n += 1;
                *n
            };
            if job.id == id1_f {
                if workers >= 2 {
                    barrier_f.wait();
                }
                done_f.fetch_add(1, Ordering::Release);
                anyhow::bail!("simulated replay failure");
            }
            if job.id == id2_f && workers >= 2 && attempt == 1 {
                barrier_f.wait();
            }
            std::fs::create_dir_all(stage)?;
            let staged = stage.join(format!("{}.jsonl", job.id));
            let b = json!({
                "battle": {
                    "allies": { "players": [{ "account_id": "101", "ship": { "id": ship } }] },
                    "enemies": { "players": [] },
                    "win": { "margin": 0.6 },
                    "imported": true
                }
            });
            std::fs::write(&staged, format!("{b}\n"))?;
            if job.id == id0_f || (job.id == id2_f && attempt == 1) {
                done_f.fetch_add(1, Ordering::Release);
            }
            Ok(Staged::File { path: staged, account: 101 })
        });

        let recent = Arc::new(Recent::open(store::Store::open(cfg.data.join("recent.jsonl"))));
        let (state, status) = (Mutex::new(Served::default()), Arc::new(Status::default()));
        assert_eq!(once(&cfg, &recent, &state, &status, 0, &read_fn, &fill_fn).await.unwrap(), 0);
        assert_eq!(status.last_json(), json!({ "filled": 4, "skipped": 1, "left": 0 }));
        if workers >= 2 {
            let observed = sentinel_at_id2_reads.lock().unwrap().clone();
            assert_eq!(
                observed,
                vec![true, false],
                "initial prepare should keep shared_cache buffered, and commit_one redo must flush it before prepare: {observed:?}"
            );
        }
        std::fs::remove_dir_all(&cfg.data).unwrap();
    }
}
