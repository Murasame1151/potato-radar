//! One-time upgrade refresh for pre-existing logs missing `research.quality.capture_end`.
//! Snapshots eligible old battles once into `research1-refresh.json`, rebuilds and seals each
//! from its local replay between battles, and uploads to `/v1/pack/research1` at most once per minute.
use crate::import;
use anyhow::Context;
use radar_core::live::replay;
use radar_core::relay::Relay;
use radar_core::{cache, history, log_pack, own, seal, upload};
use serde::{Deserialize, Serialize};
use serde_json::Value;
#[cfg(test)]
use serde_json::json;
use std::collections::{BTreeSet, HashSet};
use std::ffi::OsStr;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::oneshot;

pub(crate) const STATE_FILE: &str = "research1-refresh.json";
const STATE_VERSION: u64 = 1;
const MIN_GAP: Duration = Duration::from_secs(60);
const MAX_STATE_BYTES: usize = 2 << 20;
const MAX_SNAPSHOT_IDS: usize = 10_000;
const MAX_SCAN_ENTRIES: usize = 50_000;
const ITEM_BACKOFF_SECS: &[u64] = &[60, 300, 900, 3600, 14_400, 21_600];
const SERVER_BACKOFF_SECS: &[u64] = &[900, 1800, 3600, 7200, 21_600];
const MAX_ITEM_BACKOFF_SECS: u64 = 21_600;
const MAX_SERVER_BACKOFF_SECS: u64 = 21_600;

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PendingItem {
    id: String,
    attempts: u32,
    next_at: u64,
    // Retries spent on the network must not exhaust the allowance for missing inputs.
    #[serde(default)]
    misses: u8,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct State {
    server_next_at: u64,
    server_backoff: u32,
    items: Vec<PendingItem>,
    done: BTreeSet<String>,
}

enum Phase {
    Unloaded,
    Initializing {
        cancel: Arc<AtomicBool>,
        rx: oneshot::Receiver<Option<State>>,
    },
    Ready(State),
    InFlight {
        id: String,
        state: State,
        cancel: Arc<AtomicBool>,
        rx: oneshot::Receiver<Outcome>,
    },
    Disabled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Done,
    Ineligible,
    Missing,
    NoSeal,
    DisabledMode,
    OldServer404,
    Transient,
    Cancelled,
    SkippedThisRun,
}

enum LoadResult {
    Absent,
    Loaded(State),
    Invalid,
}

enum LogLocation {
    Own(PathBuf),
    Unsafe,
    Absent,
}

enum ModeGate {
    Allowed,
    Disabled,
    Invalid,
}

pub(crate) struct Refresher {
    data: PathBuf,
    logs: [PathBuf; 2],
    modes: Vec<String>,
    phase: Phase,
    passed: HashSet<String>,
    deferred: HashSet<String>,
    last: Option<Instant>,
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn backoff_secs(table: &[u64], step: u32) -> u64 {
    table[usize::try_from(step).unwrap_or(usize::MAX).min(table.len() - 1)]
}

fn clamp_clocks(state: &mut State, now: u64) {
    let server_cap = now.saturating_add(MAX_SERVER_BACKOFF_SECS);
    if state.server_next_at > server_cap {
        state.server_next_at = server_cap;
    }
    let item_cap = now.saturating_add(MAX_ITEM_BACKOFF_SECS);
    for item in &mut state.items {
        if item.next_at > item_cap {
            item.next_at = item_cap;
        }
    }
}

fn state_path(data: &Path) -> Option<PathBuf> {
    if !data.is_dir() {
        return None;
    }
    let path = data.join(STATE_FILE);
    (path.parent() == Some(data) && path.file_name() == Some(OsStr::new(STATE_FILE))).then_some(path)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot<T> {
    version: u64,
    state: T,
}

fn valid(state: &State) -> bool {
    if state.items.len() + state.done.len() > MAX_SNAPSHOT_IDS { return false; }
    let mut ids = HashSet::new();
    state.done.iter().chain(state.items.iter().map(|i| &i.id)).all(|id| history::is_id(id) && ids.insert(id))
}

fn load_state(data: &Path) -> LoadResult {
    let Some(path) = state_path(data) else {
        return LoadResult::Invalid;
    };
    if own::absent(&path) {
        return LoadResult::Absent;
    }
    if !own::file(&path) {
        return LoadResult::Invalid;
    }
    let Ok(file) = std::fs::File::open(&path) else {
        return LoadResult::Invalid;
    };
    let Ok(meta) = file.metadata() else {
        return LoadResult::Invalid;
    };
    if !meta.is_file() || meta.len() > MAX_STATE_BYTES as u64 {
        return LoadResult::Invalid;
    }
    let mut buf = Vec::new();
    if file.take(MAX_STATE_BYTES as u64 + 1).read_to_end(&mut buf).is_err() || buf.len() > MAX_STATE_BYTES {
        return LoadResult::Invalid;
    }
    match serde_json::from_slice::<Snapshot<State>>(&buf) {
        Ok(Snapshot { version: STATE_VERSION, state }) if valid(&state) => LoadResult::Loaded(state),
        _ => LoadResult::Invalid,
    }
}

fn save_state(data: &Path, state: &State) -> anyhow::Result<()> {
    store_if_unchanged(data, state, None)
}

fn store_if_unchanged(data: &Path, state: &State, previous: Option<&State>) -> anyhow::Result<()> {
    let path = state_path(data).context("刷新状态目录不安全")?;
    anyhow::ensure!(own::absent(&path) || own::file(&path), "刷新状态路径不是普通文件");
    anyhow::ensure!(valid(state), "刷新状态条目无效");
    let bytes = serde_json::to_vec(&Snapshot { version: STATE_VERSION, state })?;
    anyhow::ensure!(bytes.len() <= MAX_STATE_BYTES, "刷新状态文件过大");
    match (load_state(data), previous) {
        (LoadResult::Absent, None) => {}
        (LoadResult::Loaded(on_disk), Some(expected)) if on_disk == *expected => {}
        _ => anyhow::bail!("刷新状态已变化，保留现有文件"),
    }
    cache::replace(&path, bytes)?;
    Ok(())
}

fn replay_id_from_name(name: &str) -> Option<&str> {
    let id = name.get(..15)?;
    if name.as_bytes().get(15) != Some(&b'_') || !history::is_id(id) {
        return None;
    }
    Some(id)
}

#[derive(Debug, PartialEq, Eq)]
enum Scan {
    Clean,
    Incomplete,
}

/// Keep searching readable roots after an error. Only a clean scan can establish absence.
fn scan_replays(dirs: &[PathBuf], cancel: &AtomicBool, visit: impl FnMut(&str, &Path) -> bool) -> Option<Scan> {
    scan_limited(dirs, cancel, MAX_SCAN_ENTRIES, |d| std::fs::read_dir(d), visit)
}

fn scan_limited(
    dirs: &[PathBuf],
    cancel: &AtomicBool,
    mut left: usize,
    read_dir: impl Fn(&Path) -> std::io::Result<std::fs::ReadDir>,
    mut visit: impl FnMut(&str, &Path) -> bool,
) -> Option<Scan> {
    let mut scan = Scan::Clean;
    for (index, root) in dirs.iter().take(2).enumerate() {
        let mut pending = vec![root.to_path_buf()];
        while let Some(dir) = pending.pop() {
            if cancel.load(Ordering::Acquire) { return None; }
            if dir != *root && !own::dir(&dir) { scan = Scan::Incomplete; continue; }
            let entries = match read_dir(&dir) {
                Ok(entries) => entries,
                // serve puts the optional model archive second. An offline game or dangling junction still counts as unreadable.
                Err(e) if index == 1 && dir == *root && e.kind() == std::io::ErrorKind::NotFound && own::absent(root) => continue,
                Err(_) => { scan = Scan::Incomplete; continue; }
            };
            for e in entries {
                if cancel.load(Ordering::Acquire) { return None; }
                if left == 0 { return Some(Scan::Incomplete); }
                left -= 1;
                let Ok(e) = e else { scan = Scan::Incomplete; continue };
                let path = e.path();
                let Ok(ty) = e.file_type() else { scan = Scan::Incomplete; continue };
                if dir == *root && ty.is_dir() {
                    pending.push(path);
                } else if ty.is_file() && replay::is_replay(&path) {
                    let name = e.file_name();
                    let Some(id) = name.to_str().and_then(replay_id_from_name) else { continue };
                    if visit(id, &path) { return Some(scan); }
                }
            }
        }
    }
    Some(scan)
}

fn is_current_gen(head: &Value) -> bool {
    !head["research"]["quality"]["capture_end"].is_null()
}

fn build_snapshot(logs: &[PathBuf; 2], replay_dirs: &[PathBuf], cancel: &AtomicBool) -> Option<State> {
    if cancel.load(Ordering::Acquire) {
        return None;
    }
    let mut candidates = BTreeSet::new();
    for dir in logs {
        if !own::dir(dir) { continue; }
        let Ok(entries) = std::fs::read_dir(dir) else { continue };
        for e in entries.take(MAX_SCAN_ENTRIES) {
            if cancel.load(Ordering::Acquire) { return None; }
            let Ok(e) = e else { continue };
            let name = e.file_name();
            let Some(id) = name.to_str().and_then(|v| v.strip_suffix(".pack").or_else(|| v.strip_suffix(".jsonl"))) else { continue };
            if history::is_id(id) && e.file_type().is_ok_and(|t| t.is_file()) {
                candidates.insert(id.to_owned());
            }
        }
    }
    if candidates.is_empty() { return Some(State::default()); }
    let mut matched = HashSet::new();
    scan_replays(replay_dirs, cancel, |id, path| {
        if candidates.contains(id) && own::file(path) {
            matched.insert(id.to_owned());
        }
        false
    })?;
    candidates.retain(|id| {
        if !matched.contains(id) || cancel.load(Ordering::Acquire) { return false; }
        let LogLocation::Own(dir) = find_log_dir(logs, id) else { return false };
        history::read_head(&dir, id).is_some_and(|h| !is_current_gen(&h))
    });
    let mut ids: Vec<String> = candidates.into_iter().rev().collect();
    ids.truncate(MAX_SNAPSHOT_IDS);
    let items = ids
        .into_iter()
        .map(|id| PendingItem { id, ..Default::default() })
        .collect();
    if cancel.load(Ordering::Acquire) {
        return None;
    }
    Some(State {
        server_next_at: 0,
        server_backoff: 0,
        items,
        done: BTreeSet::new(),
    })
}

fn pick_next(state: &State, passed: &HashSet<String>, now: u64) -> Option<usize> {
    if state.server_next_at > now {
        return None;
    }
    state
        .items
        .iter()
        .enumerate()
        .filter(|(_, item)| !passed.contains(&item.id) && item.next_at <= now)
        .min_by(|(_, a), (_, b)| {
            (a.attempts, a.next_at, std::cmp::Reverse(a.id.as_str()))
                .cmp(&(b.attempts, b.next_at, std::cmp::Reverse(b.id.as_str())))
        })
        .map(|(i, _)| i)
}

fn find_log_dir(logs: &[PathBuf; 2], id: &str) -> LogLocation {
    let mut saw_unsafe = false;
    for dir in logs {
        if own::absent(dir) {
            continue;
        }
        if !own::dir(dir) {
            saw_unsafe = true;
            continue;
        }
        let jsonl = dir.join(format!("{id}.jsonl"));
        if !own::absent(&jsonl) {
            if own::file(&jsonl) {
                return LogLocation::Own(dir.clone());
            }
            saw_unsafe = true;
            continue;
        }
        let pack = dir.join(format!("{id}.pack"));
        if !own::absent(&pack) {
            if own::file(&pack) {
                return LogLocation::Own(dir.clone());
            }
            saw_unsafe = true;
            continue;
        }
    }
    if saw_unsafe {
        LogLocation::Unsafe
    } else {
        LogLocation::Absent
    }
}

fn mode_gate(head: &Value, modes: &[String]) -> ModeGate {
    let Some(mode) = head["battle"]["mode"].as_str() else {
        return ModeGate::Invalid;
    };
    if !upload::MODES.contains(&mode) {
        ModeGate::Invalid
    } else if modes.iter().any(|m| m == mode) {
        ModeGate::Allowed
    } else {
        ModeGate::Disabled
    }
}

fn seal_failure(err: upload::NotSent) -> Outcome {
    match err {
        upload::NotSent::Unclosed | upload::NotSent::Oversize => Outcome::Ineligible,
        upload::NotSent::NoSeal => Outcome::NoSeal,
    }
}

async fn run_one_with<B, S, SFut>(
    cfg: Arc<import::Cfg>,
    logs: [PathBuf; 2],
    modes: Vec<String>,
    id: String,
    cancel: Arc<AtomicBool>,
    build: B,
    send: S,
) -> Outcome
where
    B: Fn(&import::Cfg, &Path, &str, &[u8], &[String], &dyn Fn() -> bool) -> anyhow::Result<Option<Vec<u8>>> + Send + 'static,
    S: FnOnce(String, u64, seal::SealedPack) -> SFut + Send + 'static,
    SFut: std::future::Future<Output = anyhow::Result<u16>> + Send + 'static,
{
    if cancel.load(Ordering::Acquire) {
        return Outcome::Cancelled;
    }
    let cancel_bg = cancel.clone();
    let prepared = tokio::task::spawn_blocking(move || -> Result<(upload::Battle, seal::SealedPack), Outcome> {
        if cancel_bg.load(Ordering::Acquire) {
            return Err(Outcome::Cancelled);
        }
        let log_dir = match find_log_dir(&logs, &id) {
            LogLocation::Own(d) => d,
            LogLocation::Unsafe => return Err(Outcome::SkippedThisRun),
            LogLocation::Absent => return Err(Outcome::Missing),
        };
        let Some(head) = history::read_head(&log_dir, &id) else {
            return Err(Outcome::Missing);
        };
        if is_current_gen(&head) {
            return Err(Outcome::Ineligible);
        }
        match mode_gate(&head, &modes) {
            ModeGate::Disabled => return Err(Outcome::DisabledMode),
            ModeGate::Invalid => return Err(Outcome::Ineligible),
            ModeGate::Allowed => {}
        }
        let Some(old) = history::read_refresh_log(&log_dir, &id) else {
            return Err(Outcome::Missing);
        };
        let check = || cancel_bg.load(Ordering::Acquire);
        let mut found = None;
        let mut tried = 0;
        let mut transient = false;
        let scan = scan_replays(&cfg.replays, &cancel_bg, |candidate, path| {
            if candidate != id { return false; }
            if !own::file(path) {
                transient = true;
                return false;
            }
            tried += 1;
            match build(&cfg, path, &id, &old, &modes, &check) {
                Ok(Some(pack)) => found = Some(pack),
                Ok(None) => {}
                Err(_) => transient = true,
            }
            found.is_some() || tried >= 8 || check()
        });
        if check() || scan.is_none() { return Err(Outcome::Cancelled); }
        let pack = found.ok_or(if transient || scan == Some(Scan::Incomplete) {
            Outcome::Transient
        } else if tried == 0 {
            Outcome::Missing
        } else {
            Outcome::Ineligible
        })?;
        let head: Value = match log_pack::head(pack.as_slice()).ok().and_then(|b| serde_json::from_slice(&b).ok()) {
            Some(v) => v,
            None => return Err(Outcome::Ineligible),
        };
        match mode_gate(&head, &modes) {
            ModeGate::Disabled => return Err(Outcome::DisabledMode),
            ModeGate::Invalid => return Err(Outcome::Ineligible),
            ModeGate::Allowed => {}
        }
        let Some(battle) = upload::battle_of(&head, upload::utc_bias()) else {
            return Err(Outcome::Ineligible);
        };
        if cancel_bg.load(Ordering::Acquire) {
            return Err(Outcome::Cancelled);
        }
        let sealed = upload::prepare_upload(&pack).map_err(seal_failure)?;
        Ok((battle, sealed))
    })
    .await;

    let (battle, sealed) = match prepared {
        Ok(Ok(pair)) => pair,
        Ok(Err(outcome)) => return outcome,
        Err(_) => return Outcome::Transient,
    };
    if cancel.load(Ordering::Acquire) {
        return Outcome::Cancelled;
    }
    match send(battle.fingerprint, battle.start, sealed).await {
        Ok(200 | 201) => Outcome::Done,
        Ok(404 | 405) => Outcome::OldServer404,
        Ok(401 | 403 | 408 | 429 | 500..=599) | Err(_) => Outcome::Transient,
        Ok(400..=499) => Outcome::Done,
        Ok(_) => Outcome::Transient,
    }
}

fn apply_outcome(state: &mut State, passed: &mut HashSet<String>, id: &str, outcome: Outcome, now: u64) -> bool {
    match outcome {
        Outcome::Done | Outcome::Ineligible => {
            state.items.retain(|i| i.id != id);
            state.done.insert(id.to_owned());
            if outcome == Outcome::Done {
                state.server_backoff = 0;
                state.server_next_at = 0;
            }
            true
        }
        Outcome::DisabledMode | Outcome::SkippedThisRun => {
            passed.insert(id.to_owned());
            false
        }
        Outcome::OldServer404 => {
            let wait = backoff_secs(SERVER_BACKOFF_SECS, state.server_backoff);
            state.server_backoff = state.server_backoff.saturating_add(1);
            state.server_next_at = now.saturating_add(wait);
            true
        }
        Outcome::Transient | Outcome::Missing => {
            if let Some(item) = state.items.iter_mut().find(|i| i.id == id) {
                if outcome == Outcome::Missing {
                    item.misses = item.misses.saturating_add(1);
                    if item.misses >= 3 {
                        state.items.retain(|i| i.id != id);
                        state.done.insert(id.to_owned());
                        return true;
                    }
                }
                let wait = backoff_secs(ITEM_BACKOFF_SECS, item.attempts);
                item.attempts = item.attempts.saturating_add(1);
                item.next_at = now.saturating_add(wait);
                true
            } else {
                false
            }
        }
        Outcome::Cancelled | Outcome::NoSeal => false,
    }
}

impl Refresher {
    pub(crate) fn new(data: &Path, logs: &Path, modes: Vec<String>) -> Self {
        Self {
            data: data.to_path_buf(),
            logs: [logs.to_path_buf(), logs.with_file_name(history::OPS_LOGS)],
            modes,
            phase: Phase::Unloaded,
            passed: HashSet::new(),
            deferred: HashSet::new(),
            last: None,
        }
    }

    pub(crate) fn set_deferred(&mut self, ids: HashSet<String>) {
        self.deferred = ids;
    }

    pub(crate) fn cancel_for_battle(&mut self) {
        match &self.phase {
            Phase::Initializing { cancel, .. } | Phase::InFlight { cancel, .. } => {
                cancel.store(true, Ordering::Release);
            }
            Phase::Unloaded | Phase::Ready(_) | Phase::Disabled => {}
        }
    }

    pub(crate) fn waiting(&self) -> bool {
        match &self.phase {
            Phase::Ready(state) => state.items.len() > self.passed.len()
                && self.last.is_none_or(|t| t.elapsed() >= MIN_GAP)
                && state.server_next_at <= unix_now(),
            Phase::Disabled => false,
            _ => true,
        }
    }

    pub(crate) fn tick(&mut self, relay: &Arc<Relay>, cfg: &Arc<import::Cfg>) {
        let r = relay.clone();
        self.tick_with(
            relay,
            cfg,
            unix_now(),
            |cfg, file, id, old, modes, cancelled| {
                crate::refresh_build::build(cfg, file, id, old, modes, cancelled)
            },
            move |fingerprint, start, sealed| {
                let r = r.clone();
                async move { r.put_research1(&fingerprint, start, sealed).await }
            },
        );
    }

    fn poll_phase(&mut self, now: u64, cfg: &Arc<import::Cfg>) {
        let prev = std::mem::replace(&mut self.phase, Phase::Disabled);
        self.phase = match prev {
            Phase::Disabled => Phase::Disabled,
            Phase::Ready(state) => Phase::Ready(state),
            Phase::Unloaded => {
                if self.last.is_some_and(|t| t.elapsed() < MIN_GAP) {
                    Phase::Unloaded
                } else {
                    match load_state(&self.data) {
                        LoadResult::Loaded(mut state) => {
                            let initial = state.clone();
                            clamp_clocks(&mut state, now);
                            if initial != state && store_if_unchanged(&self.data, &state, Some(&initial)).is_err() {
                                return;
                            }
                            Phase::Ready(state)
                        }
                        LoadResult::Invalid => {
                            eprintln!("research1 刷新状态异常或版本不匹配，已停用且不覆盖");
                            Phase::Disabled
                        }
                        LoadResult::Absent => {
                            let cancel = Arc::new(AtomicBool::new(false));
                            let cancel_bg = cancel.clone();
                            let logs = self.logs.clone();
                            let replay_dirs = cfg.replays[..cfg.replays.len().min(2)].to_vec();
                            let (tx, rx) = oneshot::channel();
                            tokio::spawn(async move {
                                let res = tokio::task::spawn_blocking(move || build_snapshot(&logs, &replay_dirs, &cancel_bg))
                                    .await
                                    .ok()
                                    .flatten();
                                let _ = tx.send(res);
                            });
                            Phase::Initializing { cancel, rx }
                        }
                    }
                }
            }
            Phase::Initializing { cancel, mut rx } => match rx.try_recv() {
                Ok(Some(state)) => match save_state(&self.data, &state) {
                    Ok(()) => Phase::Ready(state),
                    Err(e) => {
                        eprintln!("research1 刷新状态保存失败: {e:#}");
                        self.last = Some(Instant::now());
                        Phase::Unloaded
                    }
                },
                Ok(None) | Err(oneshot::error::TryRecvError::Closed) => {
                    self.last = Some(Instant::now());
                    Phase::Unloaded
                }
                Err(oneshot::error::TryRecvError::Empty) => Phase::Initializing { cancel, rx },
            },
            Phase::InFlight { id, mut state, cancel, mut rx } => match rx.try_recv() {
                Ok(Outcome::NoSeal) => Phase::Disabled,
                Ok(outcome @ (Outcome::DisabledMode | Outcome::SkippedThisRun)) => {
                    self.last = None;
                    apply_outcome(&mut state, &mut self.passed, &id, outcome, now);
                    Phase::Ready(state)
                }
                Ok(outcome) => {
                    let previous = state.clone();
                    if apply_outcome(&mut state, &mut self.passed, &id, outcome, now) {
                        if matches!(outcome, Outcome::Done | Outcome::Transient | Outcome::Missing) {
                            self.last = Some(Instant::now());
                            state.server_next_at = state.server_next_at.max(now.saturating_add(MIN_GAP.as_secs()));
                        }
                        if let Err(e) = store_if_unchanged(&self.data, &state, Some(&previous)) {
                            eprintln!("research1 刷新状态保存失败: {e:#}");
                            return;
                        }
                    }
                    Phase::Ready(state)
                }
                Err(oneshot::error::TryRecvError::Closed) => Phase::Ready(state),
                Err(oneshot::error::TryRecvError::Empty) => Phase::InFlight { id, state, cancel, rx },
            },
        };
    }

    fn tick_with<B, S, SFut>(&mut self, relay: &Arc<Relay>, cfg: &Arc<import::Cfg>, now: u64, build: B, send: S)
    where
        B: Fn(&import::Cfg, &Path, &str, &[u8], &[String], &dyn Fn() -> bool) -> anyhow::Result<Option<Vec<u8>>> + Send + 'static,
        S: FnOnce(String, u64, seal::SealedPack) -> SFut + Send + 'static,
        SFut: std::future::Future<Output = anyhow::Result<u16>> + Send + 'static,
    {
        self.poll_phase(now, cfg);
        if relay.pack_resting() || self.last.is_some_and(|t| t.elapsed() < MIN_GAP) {
            return;
        }
        if !matches!(self.phase, Phase::Ready(_)) {
            return;
        }
        let Phase::Ready(state) = std::mem::replace(&mut self.phase, Phase::Disabled) else {
            unreachable!();
        };
        let skip: HashSet<String> = self.passed.union(&self.deferred).cloned().collect();
        let Some(idx) = pick_next(&state, &skip, now) else {
            self.phase = Phase::Ready(state);
            return;
        };
        let id = state.items[idx].id.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_bg = cancel.clone();
        let cfg = cfg.clone();
        let logs = self.logs.clone();
        let modes = self.modes.clone();
        let id_bg = id.clone();
        let (tx, rx) = oneshot::channel();
        tokio::spawn(async move {
            let outcome = run_one_with(cfg, logs, modes, id_bg, cancel_bg, build, send).await;
            let _ = tx.send(outcome);
        });
        self.last = Some(Instant::now());
        self.phase = Phase::InFlight {
            id,
            state,
            cancel,
            rx,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::sync::Mutex;

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("potato-radar-refresh-{name}-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        dir
    }

    fn make_cfg(root: &Path, replays: Vec<PathBuf>) -> Arc<import::Cfg> {
        Arc::new(import::Cfg {
            data: root.to_path_buf(),
            models: root.join("models"),
            region: radar_core::game::Region::Asia,
            opts: radar_core::fetch::Options::default(),
            personal: false,
            replays,
            plans: None,
            blame: None,
            listing: Arc::default(),
            view_busy: Default::default(),
        })
    }

    fn sample_head(mode: &str, date_time: &str) -> Value {
        json!({
            "battle": {
                "mode": mode,
                "map": "45_Zigzag",
                "date_time": date_time,
                "allies": {"players": [{"name": "p1", "is_self": true, "ship": {"id": "3760175088"}}]},
                "enemies": {"players": [{"name": "p2", "ship": {"id": "3760175088"}}]}
            }
        })
    }

    fn sample_pack(mode: &str, date_time: &str) -> Vec<u8> {
        let head = sample_head(mode, date_time);
        let jsonl = format!("{head}\n{{\"live\":{{\"sec\":0,\"p\":0.5}},\"stake\":\"aa\"}}\n{{\"stake\":\"bb\"}}\n");
        let pack = log_pack::pack(jsonl.as_bytes()).unwrap();
        assert!(seal::closed(&pack), "setup: test pack must have closed stake chain");
        assert!(upload::seal_for_upload(&pack).is_some(), "setup: test build must seal pack");
        pack
    }

    fn write_plain_relay(data: &Path, addr: std::net::SocketAddr) -> Arc<Relay> {
        std::fs::write(
            data.join(radar_core::relay::PLACE_FILE),
            json!({ "urls": [format!("http://{addr}")], "ca": "", "issued": 1, "public": false }).to_string(),
        )
        .unwrap();
        std::fs::write(data.join("relay-key.txt"), "1.secret\n").unwrap();
        Arc::new(Relay::new_plain_for_test(data).unwrap())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn one_time_snapshot_captures_old_logs_skips_current_gen_and_never_adds_new_games() {
        let root = tmp("snapshot");
        let data = root.join("data");
        let logs = data.join("live-log");
        let ops = data.join(history::OPS_LOGS);
        let r1 = root.join("replays1");
        let r2 = root.join("replays2");
        let r2_sub = r2.join("15.11.0.0");
        let r1_deep = r1.join("a").join("b");
        for d in [&logs, &ops, &r1_deep, &r2_sub] {
            std::fs::create_dir_all(d).unwrap();
        }

        let done_marker = data.join(upload::DONE_FILE);
        std::fs::write(&done_marker, "20261215_000000\n").unwrap();

        // Eligible .pack in live-log + .wowsreplay in replays1
        let pack_old = sample_pack("pvp", "16.12.2026 01:00:00");
        let pack_old_path = logs.join("20261216_010000.pack");
        std::fs::write(&pack_old_path, &pack_old).unwrap();
        std::fs::write(r1.join("20261216_010000_ship.wowsreplay"), b"r").unwrap();

        // Eligible .jsonl in live-log-ops + .korablireplay in replays2/15.11.0.0 (depth 1)
        let jsonl_old = format!(
            "{}\n{{\"live\":{{\"sec\":0,\"p\":0.5}}}}\n",
            sample_head("pve", "16.12.2026 02:00:00")
        );
        let jsonl_old_path = ops.join("20261216_020000.jsonl");
        std::fs::write(&jsonl_old_path, jsonl_old.as_bytes()).unwrap();
        std::fs::write(r2_sub.join("20261216_020000_ship.korablireplay"), b"r").unwrap();

        // Depth-2 replay + old log -> excluded
        std::fs::write(logs.join("20261216_030000.pack"), sample_pack("pvp", "16.12.2026 03:00:00")).unwrap();
        std::fs::write(r1_deep.join("20261216_030000_ship.wowsreplay"), b"r").unwrap();

        // Current-gen pack with research.quality.capture_end -> skipped
        let mut cur_head = sample_head("pvp", "16.12.2026 04:00:00");
        cur_head["research"] = json!({ "quality": { "capture_end": "settled" } });
        let cur_jsonl = format!("{cur_head}\n{{\"live\":{{\"sec\":0,\"p\":0.5}}}}\n");
        std::fs::write(logs.join("20261216_040000.pack"), log_pack::pack(cur_jsonl.as_bytes()).unwrap()).unwrap();
        std::fs::write(r1.join("20261216_040000_ship.wowsreplay"), b"r").unwrap();

        let cfg = make_cfg(&data, vec![r1.clone(), r2.clone()]);
        let relay = write_plain_relay(&data, "127.0.0.1:1".parse().unwrap());
        let mut refresher = Refresher::new(&data, &logs, vec!["pvp".into(), "pve".into()]);

        // First call spawns Initializing; poll until snapshot file appears.
        let cancel = AtomicBool::new(false);
        let state = build_snapshot(&[logs.clone(), ops.clone()], &[r1.clone(), r2.clone()], &cancel).unwrap();
        let ids: Vec<&str> = state.items.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, vec!["20261216_020000", "20261216_010000"]);
        save_state(&data, &state).unwrap();

        let raw = std::fs::read_to_string(data.join(STATE_FILE)).unwrap();
        for forbidden in ["replays", "live-log", ".wowsreplay", ".korablireplay", ".pack"] {
            assert!(!raw.contains(forbidden), "state file leaked path fragment {forbidden}: {raw}");
        }

        // Brand-new game played after snapshot was saved must never be added.
        std::fs::write(logs.join("20261216_090000.pack"), sample_pack("pvp", "16.12.2026 09:00:00")).unwrap();
        std::fs::write(r1.join("20261216_090000_ship.wowsreplay"), b"r").unwrap();
        refresher.poll_phase(100, &cfg);
        match &refresher.phase {
            Phase::Ready(loaded) => {
                let loaded_ids: Vec<&str> = loaded.items.iter().map(|i| i.id.as_str()).collect();
                assert_eq!(loaded_ids, vec!["20261216_020000", "20261216_010000"]);
            }
            _ => panic!("expected Phase::Ready after loading saved snapshot"),
        }
        let _ = relay;

        assert_eq!(std::fs::read_to_string(&done_marker).unwrap(), "20261215_000000\n");
        assert_eq!(std::fs::read(&pack_old_path).unwrap(), pack_old);
        assert_eq!(std::fs::read(&jsonl_old_path).unwrap(), jsonl_old.as_bytes());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn modes_gating_and_returned_head_mode_validation_never_send_disabled_modes() {
        let root = tmp("modes");
        let data = root.join("data");
        let logs = data.join("live-log");
        let ops = data.join(history::OPS_LOGS);
        let replays = root.join("replays");
        for d in [&logs, &ops, &replays] {
            std::fs::create_dir_all(d).unwrap();
        }
        let cfg = make_cfg(&data, vec![replays.clone()]);

        // Case A: old log has mode pve, enabled = ["pvp"] -> build/send not called, stays in items
        let id_a = "20261216_010000";
        std::fs::write(logs.join(format!("{id_a}.pack")), sample_pack("pve", "16.12.2026 01:00:00")).unwrap();
        std::fs::write(replays.join(format!("{id_a}_ship.wowsreplay")), b"r").unwrap();
        let build_a = Arc::new(AtomicUsize::new(0));
        let send_a = Arc::new(AtomicUsize::new(0));
        let (ba, sa) = (build_a.clone(), send_a.clone());
        let out_a = run_one_with(
            cfg.clone(),
            [logs.clone(), ops.clone()],
            vec!["pvp".into()],
            id_a.into(),
            Arc::new(AtomicBool::new(false)),
            move |_, _, _, _, _, _| {
                ba.fetch_add(1, Ordering::Relaxed);
                Ok(Some(sample_pack("pvp", "16.12.2026 01:00:00")))
            },
            move |_, _, _| {
                sa.fetch_add(1, Ordering::Relaxed);
                async { Ok(201) }
            },
        )
        .await;
        assert_eq!(out_a, Outcome::DisabledMode);
        assert_eq!(build_a.load(Ordering::Relaxed), 0);
        assert_eq!(send_a.load(Ordering::Relaxed), 0);
        let mut st_a = State {
            items: vec![PendingItem { id: id_a.into(), ..Default::default() }],
            ..Default::default()
        };
        let mut passed_a = HashSet::new();
        assert!(!apply_outcome(&mut st_a, &mut passed_a, id_a, out_a, 100));
        assert_eq!(st_a.items.len(), 1);
        assert!(!st_a.done.contains(id_a));
        assert!(passed_a.contains(id_a));

        // Case B: old log has mode pvp, enabled = ["pvp"], build returns mode pve -> send not called, stays in items
        let id_b = "20261216_020000";
        std::fs::write(logs.join(format!("{id_b}.pack")), sample_pack("pvp", "16.12.2026 02:00:00")).unwrap();
        std::fs::write(replays.join(format!("{id_b}_ship.wowsreplay")), b"r").unwrap();
        let build_b = Arc::new(AtomicUsize::new(0));
        let send_b = Arc::new(AtomicUsize::new(0));
        let (bb, sb) = (build_b.clone(), send_b.clone());
        let out_b = run_one_with(
            cfg.clone(),
            [logs.clone(), ops.clone()],
            vec!["pvp".into()],
            id_b.into(),
            Arc::new(AtomicBool::new(false)),
            move |_, _, _, _, _, _| {
                bb.fetch_add(1, Ordering::Relaxed);
                Ok(Some(sample_pack("pve", "16.12.2026 02:00:00")))
            },
            move |_, _, _| {
                sb.fetch_add(1, Ordering::Relaxed);
                async { Ok(201) }
            },
        )
        .await;
        assert_eq!(out_b, Outcome::DisabledMode);
        assert_eq!(build_b.load(Ordering::Relaxed), 1);
        assert_eq!(send_b.load(Ordering::Relaxed), 0);
        let mut st_b = State {
            items: vec![PendingItem { id: id_b.into(), ..Default::default() }],
            ..Default::default()
        };
        let mut passed_b = HashSet::new();
        assert!(!apply_outcome(&mut st_b, &mut passed_b, id_b, out_b, 100));
        assert_eq!(st_b.items.len(), 1);
        assert!(!st_b.done.contains(id_b));

        let id_c = "20261216_030000";
        std::fs::write(logs.join(format!("{id_c}.pack")), sample_pack("pvp", "16.12.2026 03:00:00")).unwrap();
        std::fs::write(replays.join(format!("{id_c}_ship.wowsreplay")), b"r").unwrap();
        let build_c = Arc::new(AtomicUsize::new(0));
        let send_c = Arc::new(AtomicUsize::new(0));
        let (bc, sc) = (build_c.clone(), send_c.clone());
        let out_c = run_one_with(
            cfg,
            [logs, ops],
            vec!["pvp".into()],
            id_c.into(),
            Arc::new(AtomicBool::new(false)),
            move |_, _, _, _, _, _| {
                bc.fetch_add(1, Ordering::Relaxed);
                Ok(Some(sample_pack("training", "16.12.2026 03:00:00")))
            },
            move |_, _, _| {
                sc.fetch_add(1, Ordering::Relaxed);
                async { Ok(201) }
            },
        )
        .await;
        assert_eq!(out_c, Outcome::Ineligible);
        assert_eq!(build_c.load(Ordering::Relaxed), 1);
        assert_eq!(send_c.load(Ordering::Relaxed), 0);
        let mut st_c = State {
            items: vec![PendingItem { id: id_c.into(), ..Default::default() }],
            ..Default::default()
        };
        let mut passed_c = HashSet::new();
        assert!(apply_outcome(&mut st_c, &mut passed_c, id_c, out_c, 100));
        assert!(st_c.items.is_empty());
        assert!(st_c.done.contains(id_c));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn rejected_first_copy_does_not_hide_the_other_replay_root() {
        let root = tmp("second-copy");
        let logs = root.join("live-log");
        let a = root.join("a");
        let b = root.join("b");
        for d in [&logs, &a, &b] { std::fs::create_dir(d).unwrap(); }
        let id = "20261216_070733";
        let name = format!("{id}_ship.wowsreplay");
        std::fs::write(a.join(&name), b"wrong").unwrap();
        std::fs::write(b.join(&name), b"right").unwrap();
        let pack = sample_pack("pvp", "16.12.2026 07:07:33");
        std::fs::write(logs.join(format!("{id}.pack")), &pack).unwrap();
        let mut count = 0;
        scan_limited(&[a.clone(), b.clone()], &AtomicBool::new(false), 1, |d| std::fs::read_dir(d), |_, _| { count += 1; false }).unwrap();
        assert_eq!(count, 1);
        let outcome = run_one_with(make_cfg(&root, vec![a, b]), [logs, root.join(history::OPS_LOGS)],
            vec!["pvp".into()], id.into(), Arc::default(),
            move |_, replay, _, _, _, _| Ok((std::fs::read(replay)? == b"right").then(|| pack.clone())),
            |_, _, _| async { Ok(201) }).await;
        assert_eq!(outcome, Outcome::Done);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn audit_x19_ca1_no_seal_stops_the_queue() {
        let root = tmp("no-seal");
        let mut r = Refresher::new(&root, &root.join("live-log"), vec!["pvp".into()]);
        let mut state = State::default();
        for id in ["20261216_070733", "20261216_070734"] {
            state.items.push(PendingItem { id: id.into(), ..Default::default() });
        }
        save_state(&root, &state).unwrap();
        let (tx, rx) = oneshot::channel();
        r.phase = Phase::InFlight { id: state.items[0].id.clone(), state: state.clone(), cancel: Arc::default(), rx };
        tx.send(seal_failure(upload::NotSent::NoSeal)).unwrap();
        r.poll_phase(100, &make_cfg(&root, vec![]));
        assert!(matches!(r.phase, Phase::Disabled));
        assert!(matches!(load_state(&root), LoadResult::Loaded(saved) if saved == state));
        own::remove_dir_all(&root).unwrap();
    }

    #[tokio::test]
    async fn audit_x19_ca2_missing_or_corrupt_inputs_retire_after_restarts() {
        let root = tmp("retire");
        let logs = root.join("live-log");
        let replays = root.join("replays");
        std::fs::create_dir(&logs).unwrap();
        std::fs::create_dir(&replays).unwrap();
        let cfg = make_cfg(&root, vec![replays, root.join("model").join("replays")]);
        let ids = ["20261216_070733", "20261216_070734", "20261216_070735"];
        std::fs::write(logs.join(format!("{}.pack", ids[1])), b"corrupt").unwrap();
        std::fs::write(logs.join(format!("{}.pack", ids[2])), sample_pack("pvp", "16.12.2026 07:07:35")).unwrap();
        let mut state = State::default();
        for id in ids {
            state.items.push(PendingItem { id: id.into(), ..Default::default() });
        }
        save_state(&root, &state).unwrap();
        for attempt in 1..=3 {
            for id in ids {
                let LoadResult::Loaded(previous) = load_state(&root) else { panic!() };
                let mut state = previous.clone();
                let outcome = run_one_with(cfg.clone(), [logs.clone(), root.join(history::OPS_LOGS)],
                    vec!["pvp".into()], id.into(), Arc::default(), |_, _, _, _, _, _| panic!("built"), |_, _, _| async { panic!("sent") }).await;
                let now = attempt * 3600;
                assert!(apply_outcome(&mut state, &mut HashSet::new(), id, outcome, now));
                assert_eq!(state.done.contains(id), attempt == 3);
                if attempt < 3 {
                    assert!(state.items.iter().any(|item| item.id == id && item.next_at > now));
                }
                store_if_unchanged(&root, &state, Some(&previous)).unwrap();
            }
        }
        assert!(matches!(load_state(&root), LoadResult::Loaded(s) if s.items.is_empty()));
        assert_eq!(seal_failure(upload::NotSent::Oversize), Outcome::Ineligible);
        own::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn audit_x19_r12_1_only_absent_archive_allows_a_clean_scan() {
        let root = tmp("optional-archive");
        let dirs = [root.join("replays"), root.join("model").join("replays")];
        let scan = || scan_replays(&dirs, &AtomicBool::new(false), |_, _| panic!("unexpected replay"));
        assert_eq!(scan(), Some(Scan::Incomplete));
        std::fs::create_dir(&dirs[0]).unwrap();
        assert_eq!(scan(), Some(Scan::Clean));
        #[cfg(windows)]
        {
            std::fs::create_dir(root.join("model")).unwrap();
            let target = root.join("archive");
            std::fs::create_dir(&target).unwrap();
            own::junction(&dirs[1], &target).unwrap();
            std::fs::remove_dir(target).unwrap();
            assert_eq!(scan(), Some(Scan::Incomplete));
        }
        own::remove_dir_all(&root).unwrap();
    }

    #[tokio::test]
    async fn audit_x19_r2_offline_replay_root_spares_misses_and_clean_misses_are_paced() {
        let root = tmp("offline-replays");
        let logs = root.join("live-log");
        let replays = root.join("replays");
        std::fs::create_dir(&logs).unwrap();
        let cfg = make_cfg(&root, vec![replays.clone()]);
        let id = "20261216_070733";
        std::fs::write(logs.join(format!("{id}.pack")), sample_pack("pvp", "16.12.2026 07:07:33")).unwrap();
        let mut state = State::default();
        for name in [id, "20261216_070734"] {
            state.items.push(PendingItem { id: name.into(), ..Default::default() });
        }
        save_state(&root, &state).unwrap();
        let mut r = Refresher::new(&root, &logs, vec!["pvp".into()]);
        for round in 1..=4 {
            if round == 4 { std::fs::create_dir(&replays).unwrap(); }
            let outcome = run_one_with(cfg.clone(), r.logs.clone(), r.modes.clone(), id.into(), Arc::default(),
                |_, _, _, _, _, _| panic!("built"), |_, _, _| async { panic!("sent") }).await;
            let LoadResult::Loaded(state) = load_state(&root) else { panic!() };
            let (tx, rx) = oneshot::channel();
            r.phase = Phase::InFlight { id: id.into(), state, cancel: Arc::default(), rx };
            r.last = Some(Instant::now() - MIN_GAP);
            tx.send(outcome).unwrap();
            let now = round * 3600;
            r.poll_phase(now, &cfg);
            let LoadResult::Loaded(saved) = load_state(&root) else { panic!() };
            assert_eq!(saved.items[0].misses, u8::from(round == 4));
            assert!(saved.done.is_empty());
            assert!(r.last.is_some_and(|t| t.elapsed() < MIN_GAP));
            assert_eq!(pick_next(&saved, &r.passed, now + 59), None);
            assert_eq!(pick_next(&saved, &r.passed, now + 60), Some(1));
        }
        own::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn audit_x19_ca3_unreadable_version_does_not_hide_other_replays() {
        let root = tmp("bad-version");
        let denied = root.join("denied");
        let good = root.join("good");
        std::fs::create_dir(&denied).unwrap();
        std::fs::create_dir(&good).unwrap();
        let file = good.join("20261216_070733_ship.wowsreplay");
        std::fs::write(&file, b"r").unwrap();
        let read = |d: &Path| {
            if d == denied { Err(std::io::ErrorKind::PermissionDenied.into()) } else { std::fs::read_dir(d) }
        };
        let mut found = Vec::new();
        let dirs = std::slice::from_ref(&root);
        assert_eq!(scan_limited(dirs, &AtomicBool::new(false), 10, read, |_, path| { found.push(path.to_owned()); false }), Some(Scan::Incomplete));
        assert_eq!(found, [file]);
        assert!(scan_limited(dirs, &AtomicBool::new(true), 10, read, |_, _| panic!()).is_none());
        own::remove_dir_all(&root).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn audit_x19_ca5_trust_selected_roots_but_not_nested_junctions() {
        let root = tmp("root-links");
        let data = root.join("data");
        let game = root.join("game");
        let outside = root.join("outside");
        for dir in [&data, &game, &outside] { std::fs::create_dir(dir).unwrap(); }
        let link = root.join("linked-data");
        own::junction(&link, &data).unwrap();
        save_state(&link, &State::default()).unwrap();
        assert!(matches!(load_state(&link), LoadResult::Loaded(_)));
        let replays = game.join("replays");
        own::junction(&replays, &outside).unwrap();
        own::junction(&outside.join("sub"), &data).unwrap();
        let id = "20261216_070733";
        let name = format!("{id}_ship.wowsreplay");
        std::fs::write(data.join(&name), b"hidden").unwrap();
        let dirs = std::slice::from_ref(&replays);
        assert!(upload::find_replay(dirs, id).is_none());
        std::fs::write(outside.join(&name), b"visible").unwrap();
        assert_eq!(upload::find_replay(dirs, id), Some(replays.join(&name)));
        let mut found = Vec::new();
        scan_replays(dirs, &AtomicBool::new(false), |_, path| { found.push(path.to_owned()); false }).unwrap();
        assert_eq!(found, [replays.join(name)]);
        own::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn audit_x19_ca6_local_rejection_keeps_server_backoff() {
        let id = "20261216_070733";
        let mut state = State { server_next_at: 100, server_backoff: 5, ..Default::default() };
        state.items.push(PendingItem { id: id.into(), ..Default::default() });
        let mut passed = HashSet::new();
        assert!(apply_outcome(&mut state, &mut passed, id, Outcome::Ineligible, 100));
        assert!(state.done.contains(id));
        assert_eq!((state.server_backoff, state.server_next_at), (5, 100));
        apply_outcome(&mut state, &mut passed, "20261216_070734", Outcome::OldServer404, 101);
        assert_eq!(state.server_next_at, 101 + 21_600);
    }

    #[test]
    fn skipped_modes_do_not_spend_an_upload_minute_or_overwrite_changed_state() {
        let root = tmp("state-switch");
        let cfg = make_cfg(&root, Vec::new());
        let mut r = Refresher::new(&root, &root.join("live-log"), vec!["pvp".into()]);
        let id = "20261216_070733";
        let mut state = State::default();
        for name in [id, "20261216_060633"] {
            state.items.push(PendingItem { id: name.into(), ..Default::default() });
        }
        save_state(&root, &state).unwrap();
        assert!(save_state(&root, &State::default()).is_err());
        for outcome in [Outcome::DisabledMode, Outcome::Done] {
            let (tx, rx) = oneshot::channel();
            r.phase = Phase::InFlight { id: id.into(), state: state.clone(), cancel: Arc::default(), rx };
            r.last = Some(Instant::now());
            tx.send(outcome).unwrap();
            if outcome == Outcome::Done { std::fs::write(root.join(STATE_FILE), b"future").unwrap(); }
            r.poll_phase(100, &cfg);
            if outcome == Outcome::DisabledMode { assert!(r.waiting()); }
        }
        assert_eq!(std::fs::read(root.join(STATE_FILE)).unwrap(), b"future");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn unusable_item_leaves_the_next_battle_eligible() {
        let mut state = State::default();
        let mut passed = HashSet::new();
        for id in ["20261219_120000", "20261219_110000"] {
            state.items.push(PendingItem { id: id.into(), ..Default::default() });
        }
        assert!(!apply_outcome(&mut state, &mut passed, "20261219_120000", Outcome::SkippedThisRun, 10));
        assert_eq!(pick_next(&state, &passed, 10), Some(1));
        assert_eq!(pick_next(&state, &HashSet::new(), 10), Some(0));
    }

    #[test]
    fn retries_backoff_old_server_404_and_no_retry_starvation() {
        let root = tmp("backoff");
        let now = 1_000_000u64;
        let id_a = "20261216_070733";
        let id_b = "20261216_060633";
        let mut state = State {
            server_next_at: 0,
            server_backoff: 0,
            items: vec![
                PendingItem { id: id_a.into(), ..Default::default() },
                PendingItem { id: id_b.into(), ..Default::default() },
            ],
            done: BTreeSet::new(),
        };
        let mut passed = HashSet::new();

        // 404 backs off the server without consuming item attempts
        assert!(apply_outcome(&mut state, &mut passed, id_a, Outcome::OldServer404, now));
        assert_eq!(state.server_backoff, 1);
        assert_eq!(state.server_next_at, now + SERVER_BACKOFF_SECS[0]);
        assert_eq!(state.items[0].attempts, 0);
        assert_eq!(pick_next(&state, &passed, now), None);
        assert_eq!(pick_next(&state, &passed, state.server_next_at - 1), None);
        let after_404 = state.server_next_at;
        assert_eq!(pick_next(&state, &passed, after_404), Some(0));

        // Transient error on A lets healthy B run immediately without starving behind A
        assert!(apply_outcome(&mut state, &mut passed, id_a, Outcome::Transient, after_404));
        assert_eq!(state.items[0].attempts, 1);
        assert_eq!(state.items[0].next_at, after_404 + ITEM_BACKOFF_SECS[0]);
        let picked = pick_next(&state, &passed, after_404).unwrap();
        assert_eq!(state.items[picked].id, id_b);
        // Even once A is due again, fresh B (attempts == 0) still runs ahead of A (attempts == 1)
        let after_item = state.items[0].next_at;
        let picked_due = pick_next(&state, &passed, after_item).unwrap();
        assert_eq!(state.items[picked_due].id, id_b);

        // B succeeds -> resets server backoff and marks done
        assert!(apply_outcome(&mut state, &mut passed, id_b, Outcome::Done, after_item));
        assert_eq!(state.server_backoff, 0);
        assert_eq!(state.server_next_at, 0);
        assert!(state.done.contains(id_b));

        // A retries and succeeds; persists across reload
        let picked_a = pick_next(&state, &passed, after_item).unwrap();
        assert_eq!(state.items[picked_a].id, id_a);
        assert!(apply_outcome(&mut state, &mut passed, id_a, Outcome::Done, after_item));
        assert!(state.items.is_empty());
        save_state(&root, &state).unwrap();
        match load_state(&root) {
            LoadResult::Loaded(reloaded) => {
                assert!(reloaded.items.is_empty());
                assert!(reloaded.done.contains(id_a) && reloaded.done.contains(id_b));
            }
            _ => panic!("expected Reloaded state"),
        }

        // Backward wall-clock jump clamps future next_at values
        let mut future = State {
            server_next_at: now + 999_999,
            server_backoff: 3,
            items: vec![PendingItem {
                id: id_a.into(),
                attempts: 2,
                next_at: now + 999_999,
                misses: 0,
            }],
            done: BTreeSet::new(),
        };
        clamp_clocks(&mut future, now);
        assert_eq!(future.server_next_at, now + MAX_SERVER_BACKOFF_SECS);
        assert_eq!(future.items[0].next_at, now + MAX_ITEM_BACKOFF_SECS);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stale_state_version_and_corrupt_state_do_not_overwrite_or_send() {
        for (name, content) in [
            (
                "stale-version",
                r#"{"version":99,"state":{"server_next_at":0,"server_backoff":0,"done":[],"items":[]}}"#,
            ),
            ("corrupt-json", "{not json"),
        ] {
            let root = tmp(name);
            let logs = root.join("live-log");
            std::fs::create_dir_all(&logs).unwrap();
            let path = root.join(STATE_FILE);
            std::fs::write(&path, content).unwrap();
            assert!(matches!(load_state(&root), LoadResult::Invalid));

            let cfg = make_cfg(&root, vec![root.join("replays")]);
            let relay = write_plain_relay(&root, "127.0.0.1:1".parse().unwrap());
            let mut refresher = Refresher::new(&root, &logs, vec!["pvp".into()]);
            let builds = Arc::new(AtomicUsize::new(0));
            let sends = Arc::new(AtomicUsize::new(0));
            let (b, s) = (builds.clone(), sends.clone());
            refresher.tick_with(
                &relay,
                &cfg,
                100,
                move |_, _, _, _, _, _| {
                    b.fetch_add(1, Ordering::Relaxed);
                    Ok(None)
                },
                move |_, _, _| {
                    s.fetch_add(1, Ordering::Relaxed);
                    async { Ok(201) }
                },
            );
            assert!(matches!(refresher.phase, Phase::Disabled));
            assert_eq!(builds.load(Ordering::Relaxed), 0);
            assert_eq!(sends.load(Ordering::Relaxed), 0);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), content);
            let _ = std::fs::remove_dir_all(&root);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancel_for_battle_aborts_before_send_without_consuming_progress() {
        let root = tmp("cancel");
        let data = root.join("data");
        let logs = data.join("live-log");
        let ops = data.join(history::OPS_LOGS);
        let replays = root.join("replays");
        for d in [&logs, &ops, &replays] {
            std::fs::create_dir_all(d).unwrap();
        }
        let id = "20261216_070733";
        std::fs::write(logs.join(format!("{id}.pack")), sample_pack("pvp", "16.12.2026 07:07:33")).unwrap();
        std::fs::write(replays.join(format!("{id}_ship.wowsreplay")), b"r").unwrap();
        let cfg = make_cfg(&data, vec![replays]);

        // Mid-build cancel (returns Err, must still yield Cancelled rather than Transient)
        let cancel1 = Arc::new(AtomicBool::new(false));
        let cancel1_b = cancel1.clone();
        let sends1 = Arc::new(AtomicUsize::new(0));
        let s1 = sends1.clone();
        let out1 = run_one_with(
            cfg.clone(),
            [logs.clone(), ops.clone()],
            vec!["pvp".into()],
            id.into(),
            cancel1,
            move |_, _, _, _, _, cancelled| {
                cancel1_b.store(true, Ordering::Release);
                assert!(cancelled());
                Err(anyhow::anyhow!("cancelled"))
            },
            move |_, _, _| {
                s1.fetch_add(1, Ordering::Relaxed);
                async { Ok(201) }
            },
        )
        .await;
        assert_eq!(out1, Outcome::Cancelled);
        assert_eq!(sends1.load(Ordering::Relaxed), 0);

        // Post-build pre-send cancel
        let cancel2 = Arc::new(AtomicBool::new(false));
        let cancel2_b = cancel2.clone();
        let sends2 = Arc::new(AtomicUsize::new(0));
        let s2 = sends2.clone();
        let out2 = run_one_with(
            cfg,
            [logs, ops],
            vec!["pvp".into()],
            id.into(),
            cancel2,
            move |_, _, _, _, _, _| {
                cancel2_b.store(true, Ordering::Release);
                Ok(Some(sample_pack("pvp", "16.12.2026 07:07:33")))
            },
            move |_, _, _| {
                s2.fetch_add(1, Ordering::Relaxed);
                async { Ok(201) }
            },
        )
        .await;
        assert_eq!(out2, Outcome::Cancelled);
        assert_eq!(sends2.load(Ordering::Relaxed), 0);

        let mut st = State {
            items: vec![PendingItem { id: id.into(), ..Default::default() }],
            ..Default::default()
        };
        let mut passed = HashSet::new();
        assert!(!apply_outcome(&mut st, &mut passed, id, out1, 100));
        assert!(!apply_outcome(&mut st, &mut passed, id, out2, 100));
        assert_eq!(st.items.len(), 1);
        assert_eq!(st.items[0].attempts, 0);
        assert!(st.done.is_empty());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn rate_limit_and_end_to_end_put_research1_preserves_fingerprint_and_auth() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let captured = Arc::new(Mutex::new(Vec::<(String, Vec<(String, String)>, Vec<u8>)>::new()));
        let cap_srv = captured.clone();
        let srv = tokio::spawn(async move {
            while let Ok((mut s, _)) = listener.accept().await {
                let cap_conn = cap_srv.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    loop {
                        let head_end = loop {
                            if let Some(at) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                break Some(at + 4);
                            }
                            match s.read(&mut tmp).await {
                                Ok(0) | Err(_) => break None,
                                Ok(n) => buf.extend_from_slice(&tmp[..n]),
                            }
                        };
                        let Some(end) = head_end else { break };
                        let head_text = String::from_utf8_lossy(&buf[..end]).into_owned();
                        let mut lines = head_text.lines();
                        let req_line = lines.next().unwrap_or_default().to_owned();
                        let headers: Vec<(String, String)> = lines
                            .filter_map(|l| l.split_once(':').map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_owned())))
                            .collect();
                        let clen: usize = headers
                            .iter()
                            .find(|(k, _)| k == "content-length")
                            .and_then(|(_, v)| v.parse().ok())
                            .unwrap_or(0);
                        while buf.len() < end + clen {
                            match s.read(&mut tmp).await {
                                Ok(0) | Err(_) => return,
                                Ok(n) => buf.extend_from_slice(&tmp[..n]),
                            }
                        }
                        let body = buf[end..end + clen].to_vec();
                        buf.drain(..end + clen);
                        cap_conn.lock().unwrap().push((req_line, headers, body));
                        let resp = "HTTP/1.1 201 Created\r\nContent-Length: 0\r\n\r\n";
                        if s.write_all(resp.as_bytes()).await.is_err() {
                            break;
                        }
                    }
                });
            }
        });

        let root = tmp("e2e");
        let data = root.join("data");
        let logs = data.join("live-log");
        let replays = root.join("replays");
        for d in [&logs, &replays] {
            std::fs::create_dir_all(d).unwrap();
        }
        let done_marker = data.join(upload::DONE_FILE);
        std::fs::write(&done_marker, "20261215_000000\n").unwrap();

        let id1 = "20261216_070733";
        let id2 = "20261216_060633";
        let pack1 = sample_pack("pvp", "16.12.2026 07:07:33");
        let pack2 = sample_pack("pvp", "16.12.2026 06:06:33");
        let log1_path = logs.join(format!("{id1}.pack"));
        std::fs::write(&log1_path, &pack1).unwrap();
        std::fs::write(logs.join(format!("{id2}.pack")), &pack2).unwrap();
        std::fs::write(replays.join(format!("{id1}_ship.wowsreplay")), b"r1").unwrap();
        std::fs::write(replays.join(format!("{id2}_ship.wowsreplay")), b"r2").unwrap();

        let expected_battle = upload::battle_of(&sample_head("pvp", "16.12.2026 07:07:33"), upload::utc_bias()).unwrap();
        let state = State {
            items: vec![
                PendingItem { id: id1.into(), ..Default::default() },
                PendingItem { id: id2.into(), ..Default::default() },
            ],
            ..Default::default()
        };
        save_state(&data, &state).unwrap();

        let relay = write_plain_relay(&data, addr);
        let cfg = make_cfg(&data, vec![replays]);
        let mut refresher = Refresher::new(&data, &logs, vec!["pvp".into()]);

        let p1 = pack1.clone();
        let r1 = relay.clone();
        refresher.tick_with(
            &relay,
            &cfg,
            1_000,
            move |_, _, _, _, _, _| Ok(Some(p1.clone())),
            move |fp, start, sealed| {
                let r = r1.clone();
                async move { r.put_research1(&fp, start, sealed).await }
            },
        );
        for _ in 0..200 {
            if !captured.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // Harvest first completion, then immediately tick again: MIN_GAP must block second upload
        tokio::time::sleep(Duration::from_millis(50)).await;
        let p2 = pack2.clone();
        let r2 = relay.clone();
        refresher.tick_with(
            &relay,
            &cfg,
            1_001,
            move |_, _, _, _, _, _| Ok(Some(p2.clone())),
            move |fp, start, sealed| {
                let r = r2.clone();
                async move { r.put_research1(&fp, start, sealed).await }
            },
        );
        tokio::time::sleep(Duration::from_millis(50)).await;

        let reqs = captured.lock().unwrap().clone();
        assert_eq!(reqs.len(), 1, "MIN_GAP must allow at most one request per minute");
        let (req_line, headers, body) = &reqs[0];
        let header = |name: &str| headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str());
        assert!(req_line.starts_with("POST /v1/pack/research1 "), "{req_line}");
        assert_eq!(header("authorization"), Some("Bearer 1.secret"));
        assert_eq!(header("content-type"), Some("application/octet-stream"));
        assert_eq!(header("x-battle"), Some(expected_battle.fingerprint.as_str()));
        assert_eq!(header("x-start"), Some(expected_battle.start.to_string().as_str()));
        assert!(!body.is_empty());

        assert_eq!(std::fs::read_to_string(&done_marker).unwrap(), "20261215_000000\n");
        assert_eq!(std::fs::read(&log1_path).unwrap(), pack1);

        srv.abort();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn bounded_unsafe_paths_refused() {
        let root = tmp("unsafe");
        let path = root.join(STATE_FILE);

        let traversal = r#"{"version":1,"state":{"server_next_at":0,"server_backoff":0,"done":[],"items":[{"id":"../20261216_070733","attempts":0,"next_at":0}]}}"#;
        std::fs::write(&path, traversal).unwrap();
        assert!(matches!(load_state(&root), LoadResult::Invalid));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), traversal);

        let repeated = PendingItem { id: "20261216_070733".into(), ..Default::default() };
        let state = State { items: vec![repeated.clone(), repeated], ..Default::default() };
        assert!(save_state(&root, &state).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), traversal);

        let oversized = vec![b' '; MAX_STATE_BYTES + 1];
        std::fs::write(&path, &oversized).unwrap();
        assert!(matches!(load_state(&root), LoadResult::Invalid));
        assert_eq!(std::fs::metadata(&path).unwrap().len(), (MAX_STATE_BYTES + 1) as u64);

        #[cfg(windows)]
        {
            let _ = std::fs::remove_file(&path);
            let outside = root.join("outside");
            std::fs::create_dir_all(&outside).unwrap();
            let target_file = outside.join("keep.txt");
            std::fs::write(&target_file, b"keep").unwrap();
            std::fs::write(outside.join("20261216_070733.pack"), sample_pack("pvp", "16.12.2026 07:07:33")).unwrap();
            std::fs::write(outside.join("20261216_070733_ship.wowsreplay"), b"r").unwrap();

            // Junction at research1-refresh.json
            own::junction(&path, &outside).unwrap();
            assert!(matches!(load_state(&root), LoadResult::Invalid));
            assert_eq!(std::fs::read(&target_file).unwrap(), b"keep");
            let _ = std::fs::remove_dir(&path);

            // Junction at live-log
            let data = root.join("data");
            let replays = root.join("replays");
            let ops = data.join(history::OPS_LOGS);
            std::fs::create_dir_all(&data).unwrap();
            std::fs::create_dir_all(&replays).unwrap();
            std::fs::create_dir_all(&ops).unwrap();
            let live_log = data.join("live-log");
            own::junction(&live_log, &outside).unwrap();
            let sub = replays.join("sub");
            own::junction(&sub, &outside).unwrap();

            scan_replays(std::slice::from_ref(&replays), &AtomicBool::new(false), |_, _| panic!("followed junction")).unwrap();
            assert!(matches!(find_log_dir(&[live_log.clone(), ops.clone()], "20261216_070733"), LogLocation::Unsafe));
            std::fs::write(replays.join("20261216_070733_ship.wowsreplay"), b"r").unwrap();
            let snap = build_snapshot(&[live_log, ops], &[replays], &AtomicBool::new(false)).unwrap();
            assert!(snap.items.is_empty());
            assert_eq!(std::fs::read(&target_file).unwrap(), b"keep");
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn deferred_ordinary_pack_is_skipped_by_refresher_without_starving_other_battles() {
        let state = State {
            server_next_at: 0,
            server_backoff: 0,
            items: vec![
                PendingItem {
                    id: "20261216_080808".into(),
                    attempts: 0,
                    next_at: 0,
                    misses: 0,
                },
                PendingItem {
                    id: "20261216_070733".into(),
                    attempts: 0,
                    next_at: 0,
                    misses: 0,
                },
            ],
            done: BTreeSet::new(),
        };
        let passed = HashSet::new();
        let deferred = HashSet::from(["20261216_080808".to_string()]);
        let skip: HashSet<String> = passed.union(&deferred).cloned().collect();
        let picked = pick_next(&state, &skip, 1_000).unwrap();
        assert_eq!(state.items[picked].id, "20261216_070733");
    }
}
