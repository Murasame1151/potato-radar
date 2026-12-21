//! The battles the radar has followed (`live-log\<yyyymmdd_hhmmss>.jsonl`, written by `radar-cli serve`), each
//! with how it ended.

use crate::live::{due, model::Blame, replay, swings};
use crate::log_pack;
use crate::upload::find_replay;
use crate::win::Token;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

const LOG_CACHE_SLOTS: usize = 4;
const LOG_CACHE_ENTRY_MAX: usize = 16 << 20;
const LOG_CACHE_TOTAL_MAX: usize = 32 << 20;
const LIST_CACHE_DIRS: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq)]
struct LogStamp {
    is_pack: bool,
    len: u64,
    mtime: SystemTime,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    mtime: SystemTime,
}

struct LogCacheEntry {
    dir: PathBuf,
    id: String,
    stamp: LogStamp,
    bytes: Arc<Vec<u8>>,
}

struct HeadCacheEntry {
    stamp: LogStamp,
    full: bool,
    /// `Some((battle, account, region))` when the first line holds a recorded battle object.
    recorded: Option<(Value, Option<i64>, Option<crate::game::Region>)>,
}

struct ListCacheDir {
    dir: PathBuf,
    heads: HashMap<String, HeadCacheEntry>,
    /// Replays already decoded without finding an ending outcome, keyed by id.
    unfinished: HashMap<String, (PathBuf, FileStamp, PathBuf)>,
    /// Replay owner account lookups for logs whose battle header lacks `account_id`.
    owners: HashMap<String, (PathBuf, FileStamp, Option<i64>)>,
}

fn log_cache() -> &'static Mutex<VecDeque<LogCacheEntry>> {
    static CACHE: OnceLock<Mutex<VecDeque<LogCacheEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(VecDeque::new()))
}

fn list_cache() -> &'static Mutex<VecDeque<ListCacheDir>> {
    static CACHE: OnceLock<Mutex<VecDeque<ListCacheDir>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(VecDeque::new()))
}

fn file_stamp(path: &Path) -> Option<FileStamp> {
    if !crate::own::file(path) {
        return None;
    }
    let meta = std::fs::symlink_metadata(path).ok()?;
    Some(FileStamp { len: meta.len(), mtime: meta.modified().ok()? })
}

/// Whether an OS I/O error is transient (e.g. file locked by the game or AV while flushing/scanning).
fn is_transient_io(io: &std::io::Error) -> bool {
    matches!(
        io.kind(),
        std::io::ErrorKind::PermissionDenied
            | std::io::ErrorKind::WouldBlock
            | std::io::ErrorKind::Interrupted
            | std::io::ErrorKind::TimedOut
    ) || matches!(io.raw_os_error(), Some(32 | 33))
}

fn transient_anyhow_io(err: &anyhow::Error) -> bool {
    err.chain().filter_map(|c| c.downcast_ref::<std::io::Error>()).any(is_transient_io)
}

fn active_log_file(log_dir: &Path, id: &str) -> Option<(PathBuf, bool, Option<LogStamp>)> {
    let jsonl = log_file(log_dir, id);
    if !crate::own::absent(&jsonl) {
        if !crate::own::file(&jsonl) {
            return None;
        }
        let stamp = std::fs::symlink_metadata(&jsonl)
            .ok()
            .and_then(|m| Some(LogStamp { is_pack: false, len: m.len(), mtime: m.modified().ok()? }));
        return Some((jsonl, false, stamp));
    }
    let packed = jsonl.with_extension("pack");
    if !crate::own::file(&packed) {
        return None;
    }
    let stamp = std::fs::symlink_metadata(&packed)
        .ok()
        .and_then(|m| Some(LogStamp { is_pack: true, len: m.len(), mtime: m.modified().ok()? }));
    Some((packed, true, stamp))
}

fn invalidate_log_cache(log_dir: &Path, id: &str) {
    let mut cache = log_cache().lock().unwrap_or_else(|e| e.into_inner());
    cache.retain(|e| !(e.dir == log_dir && e.id == id));
    drop(cache);
    let mut lists = list_cache().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(d) = lists.iter_mut().find(|d| d.dir == log_dir) {
        d.heads.remove(id);
        d.unfinished.remove(id);
        d.owners.remove(id);
    }
}

fn replay_map(dirs: &[PathBuf]) -> HashMap<String, PathBuf> {
    let entries = |d: &Path| std::fs::read_dir(d).into_iter().flatten().flatten();
    let mut map = HashMap::new();
    for d in dirs {
        for e in entries(d) {
            let is_dir = e.file_type().is_ok_and(|t| t.is_dir());
            let nested = is_dir.then(|| entries(&e.path())).into_iter().flatten();
            for item in std::iter::once(e).chain(nested) {
                let name = item.file_name();
                let Some(s) = name.to_str() else { continue };
                let Some(id) = s.get(..15).filter(|id| is_id(id) && s.as_bytes().get(15) == Some(&b'_')) else { continue };
                if map.contains_key(id) {
                    continue;
                }
                if item.file_type().ok().is_some_and(|t| t.is_file()) {
                    let path = item.path();
                    if replay::is_replay(&path) {
                        map.insert(id.to_owned(), path);
                    }
                }
            }
        }
    }
    map
}

#[cfg(test)]
static LOG_UNPACK_COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
#[cfg(test)]
thread_local! {
    static REPLAY_DECODE_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Updates `history-results.json` for a single battle `id` (O(1) per commit instead of scanning every log with `list`).
pub fn record_result(cache: &Path, replay_dirs: &[PathBuf], defs: &Path, id: &str, known_outcome: Option<(&str, u64)>) {
    if !is_id(id) {
        return;
    }
    let saved = match std::fs::read(cache) {
        Ok(bytes) => serde_json::from_slice::<Map<String, Value>>(&bytes).ok(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(Map::new()),
        Err(_) => None,
    };
    let Some(mut known) = saved else { return };
    if known.contains_key(id) {
        return;
    }
    let found = known_outcome.or_else(|| {
        let ended = |(arena, stream): (Value, Vec<u8>)| replay::results(&stream).and_then(|r| replay::outcome(&r)).or_else(|| replay::decoded_outcome(defs, &arena, &stream));
        find_replay(replay_dirs, id).and_then(|f| replay::read(&f).ok()).and_then(ended)
    });
    let Some((result, duration)) = found else { return };
    known.insert(id.to_owned(), json!({ "result": result, "duration": duration }));
    if let Err(e) = crate::cache::replace(cache, Value::Object(known).to_string()) {
        eprintln!("对局结果缓存保存失败: {e}");
    }
}

/// Newest first, one `{id, battle, result, duration}` per log. `battle` is the log's first line as stored;
/// `result` ("win" | "loss" | "draw") and `duration` (seconds) come from the finished replay `<id>_*.wowsreplay`
/// in one of `replay_dirs`: its results, or where the player left before them, how the game itself says the battle
/// ended (`replay::decoded_outcome`, with the entity definitions in `defs`); null until then.
/// Results found are kept in `cache`, a JSON object by id: the game only keeps its newest replays.
/// Logs that cannot be read are skipped.
pub fn list(log_dir: &Path, replay_dirs: &[PathBuf], cache: &Path, defs: &Path) -> Vec<Value> {
    list_with(log_dir, replay_dirs, cache, defs, try_first_line, replay::read, replay::try_owner_account)
}

fn list_with(
    log_dir: &Path,
    replay_dirs: &[PathBuf],
    cache: &Path,
    defs: &Path,
    mut read_head: impl FnMut(&Path, &str, bool) -> anyhow::Result<Option<Value>>,
    mut read_replay: impl FnMut(&Path) -> anyhow::Result<(Value, Vec<u8>)>,
    mut read_owner: impl FnMut(&Path) -> std::io::Result<Option<i64>>,
) -> Vec<Value> {
    // A replay may be gone for good: never replace unreadable results with just the ones still on disk.
    let saved = match std::fs::read(cache) {
        Ok(bytes) => serde_json::from_slice::<Map<String, Value>>(&bytes).ok(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(Map::new()),
        Err(_) => None,
    };
    let writable = saved.is_some();
    let mut known = saved.unwrap_or_default();
    let before = known.len();
    let ids = log_ids(log_dir);
    let id_set: std::collections::HashSet<&str> = ids.iter().map(String::as_str).collect();
    let mut replays: Option<HashMap<String, PathBuf>> = None;
    let mut find = |id: &str| -> Option<PathBuf> {
        replays.get_or_insert_with(|| replay_map(replay_dirs)).get(id).cloned()
    };
    let mut cached_dir = {
        let mut lists = list_cache().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pos) = lists.iter().position(|d| d.dir == log_dir) {
            lists.remove(pos).unwrap()
        } else {
            ListCacheDir {
                dir: log_dir.to_path_buf(),
                heads: HashMap::new(),
                unfinished: HashMap::new(),
                owners: HashMap::new(),
            }
        }
    };
    cached_dir.heads.retain(|id, _| id_set.contains(id.as_str()));
    cached_dir.unfinished.retain(|id, _| id_set.contains(id.as_str()));
    cached_dir.owners.retain(|id, _| id_set.contains(id.as_str()));

    let mut out = Vec::with_capacity(ids.len());
    for id in &ids {
        if !is_id(id) {
            continue;
        }
        // Only a cached row can use a preview. Read and parse the entire header
        // before considering a new replay for the results cache.
        let cached = known.contains_key(id);
        let stamp = active_log_file(log_dir, id).and_then(|(_, _, st)| st);
        let head_hit = stamp.and_then(|st| {
            let entry = cached_dir.heads.get(id)?;
            (entry.stamp == st && (cached || entry.full)).then(|| entry.recorded.clone())
        });
        let recorded = match head_hit {
            Some(entry) => entry,
            None => match read_head(log_dir, id, cached) {
                Err(e) if transient_anyhow_io(&e) => {
                    cached_dir.heads.remove(id);
                    None
                }
                res => {
                    let parsed = res.ok().flatten().and_then(|mut head| {
                        let battle = head.get_mut("battle").map(Value::take).filter(Value::is_object)?;
                        if !battle_recorded(&battle) {
                            return None;
                        }
                        let (account, region, _) = battle_owner(&battle);
                        Some((battle, account, region))
                    });
                    if let Some(st) = stamp {
                        cached_dir.heads.insert(id.clone(), HeadCacheEntry { stamp: st, full: !cached, recorded: parsed.clone() });
                    }
                    parsed
                }
            },
        };
        let Some((battle, mut account, mut region)) = recorded else { continue };
        if !cached {
            if let Some(file) = find(id) {
                let r_stamp = file_stamp(&file);
                let skip = r_stamp.is_some_and(|st| {
                    cached_dir.unfinished.get(id).is_some_and(|(p, prev, d)| *p == file && *prev == st && d.as_path() == defs)
                });
                if !skip {
                    #[cfg(test)]
                    REPLAY_DECODE_COUNT.with(|c| c.set(c.get() + 1));
                    let ended = |(arena, stream): (Value, Vec<u8>)| replay::results(&stream).and_then(|r| replay::outcome(&r)).or_else(|| replay::decoded_outcome(defs, &arena, &stream));
                    match read_replay(&file) {
                        Ok(pair) => {
                            if let Some((result, duration)) = ended(pair) {
                                known.insert(id.clone(), json!({ "result": result, "duration": duration }));
                                cached_dir.unfinished.remove(id);
                            } else if let Some(st) = r_stamp {
                                cached_dir.unfinished.insert(id.clone(), (file, st, defs.to_path_buf()));
                            }
                        }
                        Err(e) if transient_anyhow_io(&e) => {
                            cached_dir.unfinished.remove(id);
                        }
                        Err(_) => {
                            if let Some(st) = r_stamp {
                                cached_dir.unfinished.insert(id.clone(), (file, st, defs.to_path_buf()));
                            }
                        }
                    }
                }
            } else {
                cached_dir.unfinished.remove(id);
            }
        } else {
            cached_dir.unfinished.remove(id);
        }
        if account.is_none() {
            if let Some(file) = find(id) {
                let r_stamp = file_stamp(&file);
                let hit = r_stamp.and_then(|st| {
                    let (p, prev, acc) = cached_dir.owners.get(id)?;
                    (*p == file && *prev == st).then_some(*acc)
                });
                account = match hit {
                    Some(acc) => acc,
                    None => match read_owner(&file) {
                        Ok(acc) => {
                            if let Some(st) = r_stamp {
                                cached_dir.owners.insert(id.clone(), (file, st, acc));
                            }
                            acc
                        }
                        Err(e) if is_transient_io(&e) => {
                            cached_dir.owners.remove(id);
                            None
                        }
                        Err(_) => {
                            if let Some(st) = r_stamp {
                                cached_dir.owners.insert(id.clone(), (file, st, None));
                            }
                            None
                        }
                    },
                };
            }
        }
        if region.is_none() {
            region = account.and_then(crate::game::Region::from_account);
        }
        let found = known.get(id);
        out.push(json!({ "id": id, "battle": battle, "result": found.map(|f| &f["result"]), "duration": found.map(|f| &f["duration"]), "account": account, "region": region }));
    }
    {
        let mut lists = list_cache().lock().unwrap_or_else(|e| e.into_inner());
        lists.retain(|d| d.dir != log_dir);
        lists.push_back(cached_dir);
        while lists.len() > LIST_CACHE_DIRS {
            lists.pop_front();
        }
    }
    if writable && known.len() != before {
        if let Err(e) = crate::cache::replace(cache, Value::Object(known).to_string()) {
            eprintln!("对局结果缓存保存失败: {e}");
        }
    }
    out
}

/// How the live win probability of one past battle went: `[live.sec, live.p]` per logged frame that has both,
/// oldest first. None when `id` is not a battle id, has no log, or the log has no such frame.
pub fn curve(log_dir: &Path, id: &str) -> Option<Vec<(f64, f64)>> {
    #[derive(Deserialize)]
    struct Frame {
        live: Live,
    }
    #[derive(Deserialize)]
    struct Live {
        sec: Option<f64>,
        p: Option<f64>,
    }
    let log = read_log_shared(log_dir, id)?;
    // neither the first line (the battle) nor a last one still being written is a frame
    let points: Vec<_> = log.split(|b| *b == b'\n').filter_map(|line| serde_json::from_slice::<Frame>(line).ok()).filter_map(|f| Some((f.live.sec?, f.live.p?))).filter(|(s, p)| s.is_finite() && p.is_finite()).collect();
    (!points.is_empty()).then_some(points)
}

fn players_of(log: &[u8]) -> Option<Value> {
    lines_back(log).filter_map(|mut v| Some(v.get_mut("live")?.get_mut("players")?.take())).find(|p| p.as_array().is_some_and(|a| !a.is_empty()))
}

/// What every player of one past battle did: the `live.players` of its last frame that has them, which is the settled one
/// once there is one (`Settler`; the game's own frames after the battle have none). None when there is no such log, or it is from before 2026-12-11 06:09, when they were not kept yet.
pub fn players(log_dir: &Path, id: &str) -> Option<Value> {
    let log = read_log_shared(log_dir, id)?;
    players_of(&log)
}

/// What every player of one past battle pulled (`live.pulls` of the last frame that has them).
pub fn pulls(log_dir: &Path, id: &str) -> Option<Value> {
    let log = read_log_shared(log_dir, id)?;
    let found = lines_back(&log).filter_map(|mut v| Some(v.get_mut("live")?.get_mut("pulls")?.take())).find(|p| p.as_array().is_some_and(|a| !a.is_empty()));
    found
}

fn players_judged_of(log: &[u8], id: &str, ctx: &due::Ctx, results: &Path, battle: Option<&Value>) -> Option<Value> {
    let mut live = lines_back(log).filter_map(|mut v| Some(v.get_mut("live")?.take())).find(|l| l["players"].as_array().is_some_and(|a| !a.is_empty()))?;
    let settled = live["settled"] == true;
    let mut players = live["players"].take();
    let list = players.as_array_mut()?;
    if list.iter().all(|p| p["band"].is_null()) {
        let logged = || lines_back(log).find_map(|v| v["live"]["sec"].as_f64());
        let kept = || serde_json::from_str::<Value>(&std::fs::read_to_string(results).ok()?).ok()?[id]["duration"].as_f64();
        let seconds = if settled { kept().or_else(logged) } else { live["sec"].as_f64().or_else(logged) };
        if let Some(seconds) = seconds {
            let owned_battle;
            let battle = match battle {
                Some(b) => Some(b),
                None => {
                    owned_battle = first_battle_of(log);
                    owned_battle.as_ref()
                }
            };
            if let Some(battle) = battle {
                due::fill(list, battle, ctx, seconds / 60.0, settled);
            }
        }
    }
    Some(players)
}

/// `players`, each with what he should have dealt and how he compares (`due::fill`). A frame logged with them is
/// returned as it is; one from before 2026-12-12 is judged now: the settled one over the battle's length (from
/// `results`, the cache `list` keeps; else the last second logged), any other by the damage seen until it.
pub fn players_judged(log_dir: &Path, id: &str, ctx: &due::Ctx, results: &Path) -> Option<Value> {
    let log = read_log_shared(log_dir, id)?;
    players_judged_of(&log, id, ctx, results, None)
}

/// Where the win probability of one past battle swung and why (`swings::swings` over its logged frames); None when
/// there is no such log.
pub fn swings(log_dir: &Path, id: &str) -> Option<Vec<swings::Swing>> {
    let log = read_log_shared(log_dir, id)?;
    let frames: Vec<swings::Frame> = log.split(|b| *b == b'\n').skip(1).filter_map(|line| serde_json::from_value(serde_json::from_slice::<Value>(line).ok()?.get_mut("live")?.take()).ok()).collect();
    Some(swings::swings(&frames))
}

/// One past battle told again (`review::review`): from its log, the cache of results `list` keeps, the replay while it
/// is still in one of `replay_dirs`, and the user's own battles. None when there is no such log.
pub fn review(log_dir: &Path, id: &str, replay_dirs: &[PathBuf], results: &Path, rows: &[crate::recent::Row], ctx: Option<&due::Ctx>) -> Option<crate::review::Review> {
    let log = read_log_shared(log_dir, id)?;
    let battle = first_battle_of(&log)?;
    review_with_log(log_dir, id, &log, &battle, replay_dirs, results, rows, ctx)
}

/// Like `review`, letting the caller filter owned `rows` using the battle's owner account after reading the log once.
pub fn review_for(
    log_dir: &Path,
    id: &str,
    replay_dirs: &[PathBuf],
    results: &Path,
    ctx: Option<&due::Ctx>,
    rows: &mut Vec<crate::recent::Row>,
    filter: impl FnOnce(Option<i64>, &mut Vec<crate::recent::Row>),
) -> Option<crate::review::Review> {
    let log = read_log_shared(log_dir, id)?;
    let battle = first_battle_of(&log)?;
    filter(battle_owner(&battle).0, rows);
    review_with_log(log_dir, id, &log, &battle, replay_dirs, results, rows, ctx)
}

fn review_with_log(
    log_dir: &Path,
    id: &str,
    log: &[u8],
    battle: &Value,
    replay_dirs: &[PathBuf],
    results: &Path,
    rows: &[crate::recent::Row],
    ctx: Option<&due::Ctx>,
) -> Option<crate::review::Review> {
    #[derive(Deserialize)]
    struct Line {
        live: crate::review::Frame,
    }
    let frames: Vec<_> = log.split(|b| *b == b'\n').skip(1).filter_map(|line| Some(serde_json::from_slice::<Line>(line).ok()?.live)).collect();
    let judged = ctx.map_or_else(|| players_of(log), |ctx| players_judged_of(log, id, ctx, results, Some(battle)));
    let players: Vec<crate::review::Did> = judged.and_then(|p| serde_json::from_value(p).ok()).unwrap_or_default();
    let replay = find_replay(replay_dirs, id).and_then(|f| replay::read(&f).ok()).and_then(|(arena, stream)| Some((arena, replay::results(&stream)?)));
    let kept = std::fs::read_to_string(results).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).map(|mut all| all[id].take());
    let end = |v: &Value| Some((["win", "loss", "draw"].into_iter().find(|r| v["result"] == *r)?, v["duration"].as_f64()?));
    let end = kept.as_ref().and_then(end).or_else(|| replay.as_ref().and_then(|r| replay::outcome(&r.1)).map(|(result, seconds)| (result, seconds as f64)));
    let results = replay.as_ref().and_then(|(arena, results)| Some((results, crate::recent::digest::columns_of(arena, results)?)));
    let clan = clan(log_dir, id, log);
    Some(crate::review::review(&crate::review::Input { battle, frames: &frames, players: &players, end, results, rows, id, ctx, clan: clan.as_ref() }))
}

/// Gives the battles in the log their final damage: the live feed misses every hit on a ship out of the client's sight, and
/// the finished replay has the real numbers. A settled log ends with one more frame, `live.settled`, whose players all
/// have them, with their experience and who is to blame by that.
pub struct Settler {
    logs: PathBuf,
    replays: PathBuf,
    blame: Option<Blame>,
    /// expected.json: with it the settled frame says what everyone should have dealt.
    due: Option<PathBuf>,
    /// Logs with nothing left to do, and replays already tried as they were (size, written): some never get results.
    done: std::collections::HashSet<String>,
    tried: HashMap<String, (u64, SystemTime)>,
    looked: Option<Instant>,
    /// The battle just played goes into this table as soon as its replay is read, whoever asks for /recent or not.
    seen: Option<std::sync::Arc<crate::seen::Table>>,
    /// The entity definitions (`live::Defs::load`): with them a clan battle's settled frame tells it man by man.
    defs: Option<PathBuf>,
    /// The last look found nothing to settle: `pack` may take one log.
    idle: bool,
    /// Logs `pack` is not to look at again before then: not over yet, or the packing failed.
    later: HashMap<String, Instant>,
    /// Keep logs of non-recorded modes (e.g. for replay playback or upload re-check) without deleting or settling them.
    keep_unrecorded: bool,
    /// Closed until the startup mode recheck finishes so `poll`/`pack` cannot race with it.
    gate: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
}

/// The game keeps its newest 30 replays: an older log cannot be settled any more.
const NEWEST: usize = 40;
/// A log is left as it is for this long after its last line, whoever wrote it.
const QUIET: Duration = Duration::from_secs(600);
/// A log without results is packed once its last line is this old: the game writes them into the replay when the
/// battle ends, or at the latest a battle after one left early, never days later.
const STALE: Duration = Duration::from_secs(86_400);

impl Settler {
    pub fn new(logs: PathBuf, replays: PathBuf, blame: Option<Blame>) -> Self {
        Self { logs, replays, blame, due: None, done: Default::default(), tried: Default::default(), looked: None, seen: None, defs: None, idle: false, later: Default::default(), keep_unrecorded: false, gate: None }
    }

    pub fn with_gate(mut self, gate: std::sync::Arc<std::sync::atomic::AtomicBool>) -> Self {
        self.gate = Some(gate);
        self
    }

    pub fn with_seen(mut self, seen: std::sync::Arc<crate::seen::Table>) -> Self {
        self.seen = Some(seen);
        self
    }

    pub fn with_due(mut self, expected: PathBuf) -> Self {
        self.due = Some(expected);
        self
    }

    pub fn with_defs(mut self, defs: PathBuf) -> Self {
        self.defs = Some(defs);
        self
    }

    pub fn keep_unrecorded(mut self, keep: bool) -> Self {
        self.keep_unrecorded = keep;
        self
    }

    /// To be called all the time: looks every two seconds whether the game has written a replay that a log still waits for
    /// (2 to 4 s after the battle; for one left early, when the game next gets to it, up to a battle later). Settles at
    /// most one log per call, and returns its id and the frame added to it.
    pub fn poll(&mut self) -> Option<(String, String)> {
        self.poll_with(crate::live::lesta::add_sighted)
    }

    fn poll_with(&mut self, add_sighted: impl Fn(&Path, &Value, &[u8], &mut Value)) -> Option<(String, String)> {
        if self.gate.as_ref().is_some_and(|g| !g.load(std::sync::atomic::Ordering::Acquire)) {
            return None;
        }
        if self.looked.is_some_and(|t| t.elapsed() < Duration::from_secs(2)) {
            return None;
        }
        if !crate::own::dir(&self.logs) {
            return None;
        }
        self.looked = Some(Instant::now());
        for id in log_ids(&self.logs).into_iter().take(NEWEST) {
            if self.done.contains(&id) {
                continue;
            }
            // a packed log is closed: a line added now would start a .jsonl with nothing else in it
            if !crate::own::file(&log_file(&self.logs, &id)) {
                self.done.insert(id);
                continue;
            }
            let Some(file) = find_replay(std::slice::from_ref(&self.replays), &id) else { continue };
            let Some(now) = file.metadata().ok().and_then(|m| Some((m.len(), m.modified().ok()?))) else { continue };
            if self.tried.insert(id.clone(), now) == Some(now) {
                continue;
            }
            let Some(log) = read_log_uncached(&self.logs, &id) else { continue };
            let Some(last) = unsettled(&log) else {
                self.done.insert(id);
                continue;
            };
            let Some((arena, stream, mut results)) = replay::read(&file).ok().and_then(|(arena, stream)| replay::results(&stream).map(|r| (arena, stream, r))) else { continue };
            let recorded = crate::arena::recorded_json(&arena);
            if let Some(defs) = self.defs.as_deref().filter(|_| recorded || crate::arena::random_json(&arena)) {
                add_sighted(defs, &arena, &stream, &mut results);
            }
            if let Some(seen) = &self.seen {
                seen.record(&arena, &results, &id);
            }
            // With `keep_unrecorded`, leave the log in place without settling it so re-created packs match `live-log-ops`.
            if !recorded {
                if self.keep_unrecorded {
                    self.done.insert(id);
                } else {
                    match crate::own::remove_file(&log_file(&self.logs, &id)) {
                        Ok(()) => {
                            invalidate_log_cache(&self.logs, &id);
                            eprintln!("{id}: 结算说这局是{}，不记", unrecorded_label(&arena));
                        }
                        Err(e) => eprintln!("{id}: 不该记的局没删掉: {e}"),
                    }
                    // the battle's own loop may write the log again while it still looks players up: looked at once more
                    self.tried.remove(&id);
                }
                continue;
            }
            let battle = first_battle(&self.logs, &id).unwrap_or_default();
            let clan = battle["mode"] == "clan";
            let Some(mut line) = settle(last, &battle, &arena, &results, self.blame.as_ref()) else {
                eprintln!("{id}: 结算里找不到伤害或经验，留着现在的数");
                continue;
            };
            // read when a battle is settled, not at the start: the first battle after an install downloads the expected values
            if let Some((ctx, (_, seconds))) = self.due.as_ref().and_then(|expected| due::Ctx::load(expected)).zip(replay::outcome(&results)) {
                line = judged(&line, &battle, &ctx, seconds as f64 / 60.0).unwrap_or(line);
            }
            // told man by man while the replay is here to read: the game keeps its newest 30
            let told = self.defs.as_deref().filter(|_| clan).and_then(|defs| crate::clan::told(defs, &arena, &stream, &results, &ships(&battle)));
            if let Some((told, mut frame)) = told.zip(serde_json::from_str::<Value>(&line).ok()) {
                frame["live"]["clan"] = json!(told);
                line = frame.to_string();
            }
            // a log cut off in the middle of a line (the program was killed) must not swallow this one
            let gap = if log.ends_with(b"\n") { "" } else { "\n" };
            // Labels stay on disk. Never publish them as part of the served frame.
            let disk = crate::research::settled_line(&log, &line, &file, &arena, &results);
            let added = std::fs::OpenOptions::new().append(true).open(log_file(&self.logs, &id)).and_then(|mut f| f.write_all(format!("{gap}{}\n", disk.as_deref().unwrap_or(&line)).as_bytes()));
            if let Err(e) = added {
                eprintln!("{id}: 结算伤害没写进留底: {e}");
                continue;
            }
            invalidate_log_cache(&self.logs, &id);
            self.done.insert(id.clone());
            return Some((id, line));
        }
        self.idle = true;
        None
    }

    /// its id. At most one per look of `poll`, and only after a look that found nothing to settle, so the logs of an
    /// older version are converted a few at a time, the ones that can still be settled after that. A log is over when
    /// it is not the one of the battle on show (`current`), its last line is ten minutes old, and it is settled (or has
    /// no players to settle), or too old for the game to still have its replay, or a day old. Once packed it is never
    /// settled.
    pub fn pack(&mut self, current: &str) -> Option<String> {
        if self.gate.as_ref().is_some_and(|g| !g.load(std::sync::atomic::Ordering::Acquire)) {
            return None;
        }
        if !crate::own::dir(&self.logs) {
            return None;
        }
        if !std::mem::take(&mut self.idle) {
            return None;
        }
        let now = Instant::now();
        for (n, id) in log_ids(&self.logs).into_iter().enumerate() {
            if id == current || self.later.get(&id).is_some_and(|t| *t > now) {
                continue;
            }
            let file = log_file(&self.logs, &id);
            if !crate::own::file(&file) {
                continue;
            }
            // no .jsonl: packed already
            let Some(quiet) = file.metadata().ok().and_then(|m| m.modified().ok()?.elapsed().ok()) else { continue };
            if quiet < QUIET {
                continue;
            }
            let Some(log) = read_log_uncached(&self.logs, &id) else { continue };
            if n < NEWEST && quiet < STALE && unsettled(&log).is_some() {
                self.later.insert(id, now + QUIET);
                continue;
            }
            return match pack_replay(&file, &log, &id, std::slice::from_ref(&self.replays)) {
                Ok(size) => {
                    invalidate_log_cache(&self.logs, &id);
                    eprintln!("{id}: 日志压好了，{} → {size} 字节", log.len());
                    Some(id)
                }
                Err(e) => {
                    eprintln!("{id}: 日志没压成，原样留着: {e:#}");
                    self.later.insert(id, now + STALE);
                    None
                }
            };
        }
        None
    }
}

fn unique_tmp(dir: &Path, prefix: &str) -> std::io::Result<(PathBuf, std::fs::File)> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let pid = std::process::id();
    for _ in 0..64 {
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = dir.join(format!("{prefix}.{pid}.{n}.tmp"));
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(f) => return Ok((path, f)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "临时文件名冲突"))
}

/// Puts the packed form of the log at `file`, whose bytes are `log`, beside it (`pack` makes it) and removes `file`:
/// only after the packed file, read back from the disk, has given every frame again, and only if `file` has not grown
/// meanwhile. Returns the packed size; after an error the log is as it was.
#[cfg(test)]
fn pack_log(file: &Path, log: &[u8], pack: impl Fn(&[u8]) -> anyhow::Result<Vec<u8>>) -> anyhow::Result<usize> {
    pack_checked(file, log, log.len(), pack)
}

fn pack_replay(file: &Path, log: &[u8], id: &str, dirs: &[PathBuf]) -> anyhow::Result<usize> {
    let augmented = crate::research::supplement(log, id, dirs);
    pack_checked(file, augmented.as_deref().unwrap_or(log), log.len(), log_pack::pack)
}

fn pack_checked(file: &Path, log: &[u8], original_len: usize, pack: impl Fn(&[u8]) -> anyhow::Result<Vec<u8>>) -> anyhow::Result<usize> {
    anyhow::ensure!(crate::own::file(file), "{} 不是普通文件", file.display());
    let packed_file = file.with_extension("pack");
    let packed = pack(log)?;
    let dir = file.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    let stem = file.file_stem().and_then(|s| s.to_str()).unwrap_or("log");
    let (tmp, mut out) = unique_tmp(dir, &format!("{stem}.pack"))?;
    let written = (|| -> anyhow::Result<()> {
        out.write_all(&packed)?;
        out.sync_all()?; // on the disk before the original goes
        drop(out);
        log_pack::same(log, &log_pack::unpack(&std::fs::read(&tmp)?)?)?;
        anyhow::ensure!(file.metadata()?.len() == original_len as u64, "日志又多了内容");
        std::fs::rename(&tmp, &packed_file)?;
        Ok(())
    })();
    if written.is_err() {
        let _ = crate::own::remove_file(&tmp);
    }
    written?;
    crate::own::remove_file(file)?;
    Ok(packed.len())
}

/// The last frame with players, at the clock of the last frame of all; None when the log is settled or has no players.
/// A log settled before 2026-12-12 has no experience in it yet, and is taken up again; a clan battle's never has any.
fn unsettled(log: &[u8]) -> Option<Value> {
    let mut clock = None;
    let clan = || log.split(|b| *b == b'\n').next().and_then(|l| serde_json::from_slice::<Value>(l).ok()).is_some_and(|first| first["battle"]["mode"] == "clan");
    for mut frame in lines_back(log) {
        clock = clock.or(frame["clock"].as_f64());
        if let Some(players) = frame["live"]["players"].as_array().filter(|a| !a.is_empty()) {
            if players.iter().any(|p| p["xp"].is_number()) || frame["live"]["settled"] == true && clan() {
                return None;
            }
            frame["clock"] = json!(clock);
            return Some(frame);
        }
    }
    None
}

/// `last` as the frame that closes the log of `battle`; None when a WG battle's results have no damage, xp, or own
/// damage to settle, when a Lesta battle's results have no `playersPublicInfo` rows, or when it has been settled
/// already and there is no experience to add.
pub fn settle(mut last: Value, battle: &Value, arena: &Value, results: &Value, blame: Option<&Blame>) -> Option<String> {
    let live = &mut last["live"];
    // a clan battle gives a side the same experience each, on borrowed accounts: nobody is judged or coloured by it
    // (user, 2026-12-17: "结算每个人胜率都是一样的，需要屏蔽掉经验的影响")
    let (xp, sunk) = (replay::final_xp(results).filter(|_| battle["mode"] != "clan"), replay::final_sunk(results));
    if xp.is_none() && live["settled"] == true {
        return None;
    }
    let players = live["players"].as_array_mut()?;
    let seen: Vec<_> = players.iter().filter_map(|p| Some((p["account"].as_i64()?, p["damage"].as_i64()?))).collect();
    // `fullDataList`, enemies seen long enough from `lesta::SIGHTED`, and the rest keep their live damage
    let lesta = crate::live::lesta::is(arena);
    let has_rows = results["playersPublicInfo"].as_object().is_some_and(|rows| rows.values().any(Value::is_array));
    if lesta && !has_rows {
        return None;
    }
    let damage = (!lesta).then(|| replay::final_damage(results, &seen)).flatten();
    let own = damage.is_none().then(|| own_damage(arena, results)).flatten();
    if !lesta && damage.is_none() && xp.is_none() && own.is_none() {
        return None;
    }
    let spot = (!lesta).then(|| replay::final_spot(results, &seen)).flatten();
    let tokens = tokens(battle);
    let mut teams: HashMap<i64, i64> = players.iter().filter_map(|p| Some((p["account"].as_i64()?, p["team"].as_i64()?))).collect();
    if let Some(rows) = results["playersPublicInfo"].as_object() {
        for r in rows.values().filter_map(Value::as_array) {
            if let Some((a, t)) = r.get(crate::recent::digest::ACCOUNT).and_then(Value::as_i64).zip(r.get(crate::recent::digest::TEAM).and_then(Value::as_i64)) {
                teams.insert(a, t);
            }
        }
    }
    let my_team = results["accountDBID"].as_i64().and_then(|me| teams.get(&me).copied());
    for p in players {
        let Some(account) = p["account"].as_i64() else { continue };
        match damage.as_ref().map(|d| d.get(&account)) {
            Some(Some(d)) => (p["damage"], p["exact"]) = (json!(d), json!(true)),
            Some(None) => continue,
            // Lesta: own damage is in `fullDataList`; an enemy the client had in sight long enough has all his damage seen (`lesta::SIGHTED_SHARE`)
            None => {
                let is_enemy = my_team.zip(teams.get(&account).copied()).is_some_and(|(mine, theirs)| mine != theirs);
                let d = own
                    .filter(|(me, _)| *me == account)
                    .map(|(_, d)| d)
                    .or_else(|| is_enemy.then(|| results[crate::live::lesta::SIGHTED][account.to_string()].as_u64().and_then(|d| u32::try_from(d).ok()).map(i64::from)).flatten());
                if let Some(d) = d {
                    (p["damage"], p["exact"], p["credit"]) = (json!(d), json!(true), json!(0));
                }
            }
        }
        let dealt = p["damage"].as_f64().unwrap_or(0.0) + if p["exact"] == true { 0.0 } else { p["credit"].as_f64().unwrap_or(0.0) };
        if let Some(spot) = spot.as_ref().and_then(|s| s.get(&account)) {
            p["spot"] = json!(spot);
        }
        if let Some(sunk) = sunk.get(&account) {
            p["sunk"] = json!(sunk);
        }
        let xp = xp.as_ref().and_then(|xp| xp.get(&account));
        p["xp"] = json!(xp);
        if let Some((xp, blame)) = xp.zip(blame.filter(|b| b.after)) {
            let verdict = tokens.get(&account).zip(p["sunk"].as_f64()).and_then(|(t, sunk)| blame.judge_after(t, sunk, *xp as f64));
            (p["blame"], p["usual_xp"]) = (json!(verdict.map(|v| v.0)), json!(verdict.map(|v| v.1)));
        } else if p["blame"][1].as_f64().zip(blame).is_some_and(|(usual, blame)| blame.cleared(usual, dealt)) {
            p["blame"] = Value::Null; // no experience to go by: he did his share after all
        }
    }
    // as after any battle: no time, no chance, nothing to weigh
    for (key, value) in [("settled", json!(true)), ("stage", json!(3)), ("sec", Value::Null), ("p", Value::Null), ("risk", Value::Null), ("alerts", json!([])), ("ship_weights", json!([])), ("zone_weights", json!([]))] {
        live[key] = value;
    }
    // how it ended for the player, from the replay: the uploaded packs had no result (user, 2026-12-19: "可以，就这么做")
    if let Some((result, _)) = replay::outcome(results) {
        live["result"] = json!(result);
    }
    last["clock"] = json!(last["clock"].as_f64()? + 1.0); // the windows tell a new frame by its clock
    Some(last.to_string())
}

/// For a Lesta results packet (`own_full`), the recording player's `(accountDBID, damage)` from his full row.
/// None for WG, or when `accountDBID`, the layout, or `fullDataList` (at its expected length) is missing.
fn own_damage(arena: &Value, results: &Value) -> Option<(i64, i64)> {
    if !crate::live::lesta::is(arena) {
        return None;
    }
    let me = results["accountDBID"].as_i64()?;
    let c = crate::recent::digest::columns_of(arena, results)?;
    let v = crate::recent::digest::full_row(c, results)?.get(c.damage)?;
    let d = if v.is_null() {
        0
    } else {
        v.as_i64()
            .filter(|&d| d >= 0)
            .or_else(|| v.as_f64().filter(|d| d.is_finite() && *d >= 0.0 && *d < i64::MAX as f64).map(|d| d as i64))?
    };
    Some((me, d))
}

/// The settled frame `line` with every player's due, ratio and band over the `minutes` the battle lasted.
fn judged(line: &str, battle: &Value, ctx: &due::Ctx, minutes: f64) -> Option<String> {
    let mut frame: Value = serde_json::from_str(line).ok()?;
    due::fill(frame["live"]["players"].as_array_mut()?, battle, ctx, minutes, true);
    Some(frame.to_string())
}

/// A ship type's (class, tier), from the ships of a logged battle.
fn ships(battle: &Value) -> impl Fn(i64) -> (String, u8) + '_ {
    let all = || ["allies", "enemies"].into_iter().flat_map(|side| battle[side]["players"].as_array().into_iter().flatten()).map(|p| &p["ship"]);
    move |id| {
        let ship = all().find(|s| s["id"].as_str().and_then(|i| i.parse().ok()).or(s["id"].as_i64()) == Some(id));
        ship.map_or_else(Default::default, |s| (s["kind"].as_str().unwrap_or_default().into(), s["tier"].as_u64().unwrap_or(0) as u8))
    }
}

/// The clan battle `id` told man by man (`clan::Review`, in its settled frame), with who fired without result by the
/// medians of the clan battles kept in `log_dir`. None for any other battle, and for one settled without it.
fn clan(log_dir: &Path, id: &str, log: &[u8]) -> Option<crate::clan::Review> {
    let kept = |log: &[u8]| lines_back(log).find_map(|mut f| serde_json::from_value::<crate::clan::Review>(f.get_mut("live")?.get_mut("clan")?.take()).ok());
    let mut told = kept(log)?;
    let others = clan_battles(log_dir, id);
    let own = told.clone();
    let all: Vec<&crate::clan::Review> = others.iter().chain([&own]).collect();
    crate::clan::fired(&mut told, &all);
    Some(told)
}

/// The newest clan battles kept in `log_dir` as their settled frames tell them, but for the battle `but`.
/// shortcut: every one of these logs is read whenever a clan battle starts or is opened; keep the medians in a file if that is felt
fn clan_battles(log_dir: &Path, but: &str) -> Vec<crate::clan::Review> {
    let kept = |log: &[u8]| lines_back(log).find_map(|mut f| serde_json::from_value::<crate::clan::Review>(f.get_mut("live")?.get_mut("clan")?.take()).ok());
    log_ids(log_dir).into_iter().filter(|id| id != but && first_battle(log_dir, id).is_some_and(|b| b["mode"] == "clan")).take(CLAN_LOGS).filter_map(|id| kept(&read_log_uncached(log_dir, &id)?)).collect()
}

/// What each ship usually fires and deals a second in the clan battles kept in `log_dir`: what the live alerts of the
/// next one measure "fires without result" by.
pub fn clan_usual(log_dir: &Path) -> crate::clan::Usual {
    let all = clan_battles(log_dir, "");
    crate::clan::Usual::of(&all.iter().collect::<Vec<_>>())
}

/// The newest clan battles "fired without result" is measured by.
const CLAN_LOGS: usize = 60;

/// Account -> what `Blame` judges a player of a logged battle by.
fn tokens(battle: &Value) -> HashMap<i64, Token> {
    let side = |name: &str, ally: f64| {
        let players = battle[name]["players"].as_array().into_iter().flatten();
        players.filter_map(move |p| {
            let ready = |v: Option<f64>| v.filter(|_| p["status"] == "ready");
            let vals = std::collections::BTreeMap::from([
                ("score".into(), ready(p["score"].as_f64())),
                ("log_battles".into(), ready(p["overall"]["battles"].as_f64().map(f64::ln_1p))), // Blame::band skips new accounts
            ]);
            let token = Token { ally, me: 0.0, tier: p["ship"]["tier"].as_f64()?, cls: p["ship"]["kind"].as_str()?.into(), bot: 0.0, hidden: 0.0, afk: 0.0, in_div: 0.0, vals };
            Some((p["account_id"].as_str()?.parse().ok()?, token))
        })
    };
    side("allies", 1.0).chain(side("enemies", 0.0)).collect()
}

pub const OPS_LOGS: &str = "live-log-ops";

/// Packs every log in `logs` (one outside the history: `OPS_LOGS`) quiet for `QUIET` and not the battle on show
/// (`current`). Nothing settles these, so there is nothing to wait for. Returns how many were packed.
pub fn pack_quiet(logs: &Path, current: &str) -> usize {
    pack_operations(logs, current, &[])
}

pub(crate) fn pack_operations(logs: &Path, current: &str, dirs: &[PathBuf]) -> usize {
    if !crate::own::dir(logs) {
        return 0;
    }
    let quiet = |file: &Path| file.metadata().ok().and_then(|m| m.modified().ok()?.elapsed().ok()).is_some_and(|q| q >= QUIET);
    let pack = |id: &String| {
        let file = log_file(logs, id);
        // no .jsonl: packed already
        let ok = id != current && crate::own::file(&file) && quiet(&file) && read_log_uncached(logs, id).is_some_and(|log| pack_replay(&file, &log, id, dirs).map_err(|e| eprintln!("{id}: 日志没压成，原样留着: {e:#}")).is_ok());
        if ok {
            invalidate_log_cache(logs, id);
        }
        ok
    };
    log_ids(logs).iter().filter(|id| pack(id)).count()
}

/// Upper bound on a battle log read into memory (matches `log_pack`'s uncompressed limit).
const MAX_LOG_BYTES: usize = 64 << 20;
/// Upper bound on a battle log's first line (matches `log_pack`'s header limit).
const MAX_HEAD_BYTES: usize = 16 << 20;

fn read_own_bounded(path: &Path, max_bytes: usize) -> Option<Vec<u8>> {
    if !crate::own::file(path) {
        return None;
    }
    let file = std::fs::File::open(path).ok()?;
    if file.metadata().ok()?.len() > max_bytes as u64 {
        return None;
    }
    let mut buf = Vec::new();
    file.take((max_bytes as u64).saturating_add(1)).read_to_end(&mut buf).ok()?;
    (buf.len() <= max_bytes).then_some(buf)
}

/// Battle ids in the log folder, newest first: the logs as `serve` writes them and the packed ones.
fn log_ids(log_dir: &Path) -> Vec<String> {
    if !crate::own::dir(log_dir) {
        return Vec::new();
    }
    let name = |e: std::fs::DirEntry| {
        e.file_type().ok().filter(|t| t.is_file())?;
        e.file_name().to_str().and_then(|n| n.strip_suffix(".jsonl").or(n.strip_suffix(".pack"))).map(str::to_owned)
    };
    let mut ids: Vec<String> = std::fs::read_dir(log_dir).into_iter().flatten().flatten().filter_map(name).collect();
    ids.sort_unstable_by(|a, b| b.cmp(a));
    ids.dedup();
    ids
}

/// Where `serve` writes the log of a battle; once packed (`Settler::pack`) it is the same name ending in `.pack`.
fn log_file(log_dir: &Path, id: &str) -> PathBuf {
    log_dir.join(format!("{id}.jsonl"))
}

/// The log at `file` (`log_file`) as `serve` wrote it, also when only the packed one is left. While both are there
/// the .jsonl is the whole one: the packed file replaces it only once it is known to hold the same.
pub(crate) fn read_file(file: &Path) -> Option<Vec<u8>> {
    std::fs::read(file).ok().or_else(|| {
        let packed = file.with_extension("pack");
        log_pack::unpack(&std::fs::read(&packed).ok()?).map_err(|e| eprintln!("{}: {e:#}", packed.display())).ok()
    })
}

/// Every line of a log that is JSON, last first.
fn lines_back(log: &[u8]) -> impl Iterator<Item = Value> + '_ {
    log.rsplit(|b| *b == b'\n').filter_map(|line| serde_json::from_slice(line).ok())
}

/// The id comes from a URL and becomes a file name: yyyymmdd_hhmmss and nothing else.
pub fn is_id(id: &str) -> bool {
    id.len() == 15 && id.bytes().enumerate().all(|(i, b)| if i == 8 { b == b'_' } else { b.is_ascii_digit() })
}

pub fn read_log(log_dir: &Path, id: &str) -> Option<Vec<u8>> {
    Some(read_log_shared(log_dir, id)?.as_ref().clone())
}

fn read_log_uncached(log_dir: &Path, id: &str) -> Option<Vec<u8>> {
    if !is_id(id) || !crate::own::dir(log_dir) {
        return None;
    }
    let (path, is_pack, _) = active_log_file(log_dir, id)?;
    let raw = read_own_bounded(&path, MAX_LOG_BYTES)?;
    if is_pack {
        log_pack::unpack(&raw).map_err(|e| eprintln!("{}: {e:#}", path.display())).ok()
    } else {
        Some(raw)
    }
}

/// Shared, bounded 4-slot LRU read of a battle log (invalidated by `(is_pack, len, mtime)`).
pub fn read_log_shared(log_dir: &Path, id: &str) -> Option<Arc<Vec<u8>>> {
    if !is_id(id) || !crate::own::dir(log_dir) {
        return None;
    }
    let Some((path, is_pack, stamp)) = active_log_file(log_dir, id) else {
        invalidate_log_cache(log_dir, id);
        return None;
    };
    if let Some(st) = stamp {
        let mut cache = log_cache().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pos) = cache.iter().position(|e| e.dir == log_dir && e.id == id) {
            if cache[pos].stamp == st {
                let entry = cache.remove(pos).unwrap();
                let bytes = entry.bytes.clone();
                cache.push_back(entry);
                return Some(bytes);
            }
            cache.remove(pos);
        }
    }
    #[cfg(test)]
    LOG_UNPACK_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let raw = read_own_bounded(&path, MAX_LOG_BYTES)?;
    let bytes = if is_pack {
        log_pack::unpack(&raw).map_err(|e| eprintln!("{}: {e:#}", path.display())).ok()?
    } else {
        raw
    };
    let shared = Arc::new(bytes);
    if let Some(st) = stamp.filter(|_| shared.len() <= LOG_CACHE_ENTRY_MAX) {
        let mut cache = log_cache().lock().unwrap_or_else(|e| e.into_inner());
        cache.retain(|e| !(e.dir == log_dir && e.id == id));
        cache.push_back(LogCacheEntry {
            dir: log_dir.to_path_buf(),
            id: id.to_owned(),
            stamp: st,
            bytes: shared.clone(),
        });
        while cache.len() > LOG_CACHE_SLOTS {
            cache.pop_front();
        }
        let mut total: usize = cache.iter().map(|e| e.bytes.len()).sum();
        while total > LOG_CACHE_TOTAL_MAX && cache.len() > 1 {
            if let Some(evicted) = cache.pop_front() {
                total = total.saturating_sub(evicted.bytes.len());
            }
        }
    }
    Some(shared)
}

/// A candidate for the one-time replay refresh. Keep normal history fallback and retention separate.
pub fn read_refresh_log(log_dir: &Path, id: &str) -> Option<Vec<u8>> {
    if !is_id(id) || !crate::own::dir(log_dir) {
        return None;
    }
    let file = log_file(log_dir, id);
    if !crate::own::absent(&file) {
        return read_own_bounded(&file, MAX_LOG_BYTES);
    }
    log_pack::unpack(&read_own_bounded(&file.with_extension("pack"), MAX_LOG_BYTES)?).ok()
}

/// A log's first line as JSON (`{"battle": …, "seats": …}`), validated and bounded without reading the frames after it.
pub fn read_head(log_dir: &Path, id: &str) -> Option<Value> {
    if !is_id(id) || !crate::own::dir(log_dir) {
        return None;
    }
    let file = log_file(log_dir, id);
    if !crate::own::absent(&file) {
        if !crate::own::file(&file) {
            return None;
        }
        let f = std::fs::File::open(&file).ok()?;
        let mut line = Vec::new();
        std::io::BufReader::new(f.take((MAX_HEAD_BYTES as u64).saturating_add(1)))
            .read_until(b'\n', &mut line)
            .ok()?;
        if line.is_empty() || line.len() > MAX_HEAD_BYTES {
            return None;
        }
        return serde_json::from_slice(&line).ok();
    }
    let packed = file.with_extension("pack");
    if !crate::own::file(&packed) {
        return None;
    }
    let f = std::fs::File::open(&packed).ok()?;
    if f.metadata().ok()?.len() > MAX_LOG_BYTES as u64 {
        return None;
    }
    let head = log_pack::head(f.take(MAX_LOG_BYTES as u64)).ok()?;
    serde_json::from_slice(&head).ok()
}

fn try_first_line(log_dir: &Path, id: &str, listing: bool) -> anyhow::Result<Option<Value>> {
    if !is_id(id) {
        return Ok(None);
    }
    let (file, mut line) = (log_file(log_dir, id), String::new());
    match std::fs::File::open(&file) {
        Ok(log) => {
            std::io::BufReader::new(log).read_line(&mut line)?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let pack = std::fs::File::open(file.with_extension("pack"))?;
            if listing {
                return Ok(Some(log_pack::listing_head(pack)?));
            }
            let raw = log_pack::head(pack)?;
            let Ok(text) = String::from_utf8(raw) else { return Ok(None) };
            line = text;
        }
        Err(e) => return Err(e.into()),
    }
    Ok(serde_json::from_str(&line).ok())
}

/// A log's first line: `{"battle": …, "seats": …}`, read without the frames after it.
fn first_line(log_dir: &Path, id: &str, listing: bool) -> Option<Value> {
    try_first_line(log_dir, id, listing).ok().flatten()
}

/// The `battle` object of a log's first line.
fn first_battle_of(log: &[u8]) -> Option<Value> {
    let first = log.split(|b| *b == b'\n').next()?;
    let battle = serde_json::from_slice::<Value>(first).ok()?.get_mut("battle")?.take();
    battle.is_object().then_some(battle)
}

/// The `battle` object of a log's first line.
pub(crate) fn first_battle(log_dir: &Path, id: &str) -> Option<Value> {
    let battle = first_line(log_dir, id, false)?.get_mut("battle")?.take();
    battle.is_object().then_some(battle)
}

/// line, written since 2026-12-17. None for a battle without a log, or one logged before. The personal correction
/// the model saw.
pub fn seats(log_dir: &Path, id: &str) -> Option<radar_model_sys::PlanView> {
    serde_json::from_value(first_line(log_dir, id, false)?.get_mut("seats")?.take()).ok()
}

/// Recording player's `(account_id, region, name)` from a logged `battle` object.
pub fn battle_owner(battle: &Value) -> (Option<i64>, Option<crate::game::Region>, Option<String>) {
    let self_player = battle["allies"]["players"].as_array().and_then(|ps| ps.iter().find(|p| p["is_self"] == true));
    let account = self_player.and_then(|p| p["account_id"].as_str()?.parse::<i64>().ok()).filter(|&a| a > 0);
    let name = self_player.and_then(|p| p["name"].as_str()).filter(|s| !s.is_empty()).map(str::to_owned);
    let region = battle["region"].as_str().and_then(crate::game::Region::parse).or_else(|| account.and_then(crate::game::Region::from_account));
    (account, region, name)
}

/// Whether a logged `battle` view contains any game-spawned bot seat (status `"bot"`, `:` name prefix, or `account_id <= 0`).
pub fn battle_has_bots(battle: &Value) -> bool {
    ["allies", "enemies"].into_iter().any(|side| {
        battle[side]["players"].as_array().is_some_and(|ps| {
            ps.iter().any(|p| {
                p["status"].as_str() == Some("bot")
                    || p["name"].as_str().is_some_and(crate::arena::is_bot_name)
                    || p["account_id"].as_str().and_then(|s| s.parse::<i64>().ok()).is_some_and(|a| a <= 0)
            })
        })
    })
}

fn has_empty_side(battle: &Value) -> bool {
    ["allies", "enemies"].into_iter().any(|side| battle[side]["players"].as_array().is_some_and(Vec::is_empty))
}

/// Whether a logged `battle` object passes the current recording rule (`arena::recorded` by mode, plus for `pvp`:
/// no bots and neither side empty). Minimal logs without a `mode` field are kept.
pub(crate) fn battle_recorded(battle: &Value) -> bool {
    let Some(mode) = battle["mode"].as_str().filter(|m| !m.is_empty()) else {
        return true;
    };
    if !crate::arena::recorded(Some(mode), None) {
        return false;
    }
    !(mode == "pvp" && (battle_has_bots(battle) || has_empty_side(battle)))
}

/// Recording player's account id from the log of `id`, if recorded.
pub fn battle_account(log_dir: &Path, id: &str) -> Option<i64> {
    first_battle(log_dir, id).and_then(|b| battle_owner(&b).0)
}

/// In the data folder once `recheck_modes` (pass 2) has been through it.
pub const MODES_CHECKED: &str = "modes-checked-2";
/// Backup folder beside `live-log` where `recheck_modes` moves removed logs instead of deleting them.
pub const REMOVED_LOGS: &str = "live-log-removed";

#[derive(Debug, Default, PartialEq, Eq)]
pub struct RecheckReport {
    pub removed: Vec<String>,
    pub undecidable: Vec<String>,
    pub move_failed: bool,
}

/// Writes `modes-checked-2` beside `logs` once the full startup recheck (including personal correction) succeeds
/// without any failed log backup move.
pub fn mark_modes_checked(logs: &Path, report: &RecheckReport) {
    if report.move_failed {
        return;
    }
    let marker = logs.with_file_name(MODES_CHECKED);
    if !crate::own::absent(&marker) {
        return;
    }
    if let Err(e) = std::fs::OpenOptions::new().write(true).create_new(true).open(&marker) {
        if e.kind() != std::io::ErrorKind::AlreadyExists {
            eprintln!("记不下模式已重判: {e}");
        }
    }
}

fn copy_replace(src: &Path, removed_dir: &Path, dst: &Path) -> std::io::Result<()> {
    let prefix = dst.file_name().and_then(|s| s.to_str()).unwrap_or("backup");
    let (tmp, mut out) = unique_tmp(removed_dir, prefix)?;
    let res = (|| -> std::io::Result<()> {
        let mut inp = std::fs::File::open(src)?;
        std::io::copy(&mut inp, &mut out)?;
        out.sync_all()?;
        drop(out);
        std::fs::rename(&tmp, dst)
    })();
    if res.is_err() {
        let _ = crate::own::remove_file(&tmp);
    }
    res
}

fn move_to_backup(src: &Path, removed_dir: &Path) -> std::io::Result<()> {
    if !crate::own::file(src) {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("{} 不是普通文件", src.display())));
    }
    if crate::own::absent(removed_dir) {
        std::fs::create_dir_all(removed_dir)?;
    }
    if !crate::own::dir(removed_dir) {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("{} 不是本程序自己的目录", removed_dir.display())));
    }
    let dst = removed_dir.join(src.file_name().ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "缺少文件名"))?);
    if !crate::own::absent(&dst) && !crate::own::file(&dst) {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("{} 不是普通文件", dst.display())));
    }
    if std::fs::rename(src, &dst).is_err() {
        copy_replace(src, removed_dir, &dst)?;
        crate::own::remove_file(src)?;
    }
    Ok(())
}

fn unrecorded_label(arena: &Value) -> &str {
    if crate::arena::random_json(arena) && crate::arena::has_bots_json(arena) {
        "补了机器人的随机战"
    } else {
        arena["matchGroup"].as_str().unwrap_or("别的模式")
    }
}

/// Once, after the version that tells a finished battle's mode from its results (`arena::settle_group`, 2026-12-18):
/// checks battles with replays by their results packet, and logs without a replay by their stored mode, bots, and
/// empty-side check, moving removed logs to `live-log-removed\` and marking them non-random in `seen`. Passing `pvp`
pub fn recheck_modes(logs: &Path, replay_dirs: &[PathBuf], seen: &crate::seen::Table) -> RecheckReport {
    let marker = logs.with_file_name(MODES_CHECKED);
    // anything under the name counts, a dangling link too: as serve's and mark_modes_checked's own looks do
    if !crate::own::absent(&marker) {
        return RecheckReport::default();
    }
    let logs_ok = crate::own::dir(logs);
    if !logs_ok && !crate::own::absent(logs) {
        eprintln!("模式复查：{} 不是本程序自己的目录，跳过", logs.display());
        return RecheckReport { move_failed: true, ..Default::default() };
    }
    let mut files = Vec::new();
    for dir in replay_dirs {
        crate::recent::store::replays(dir, &mut files);
    }
    let mut replay_by_id: std::collections::BTreeMap<String, PathBuf> = std::collections::BTreeMap::new();
    for file in files {
        if let Some(id) = file.file_name().and_then(|n| n.to_str()).and_then(crate::recent::store::replay_id) {
            replay_by_id.entry(id.to_owned()).or_insert(file);
        }
    }
    let removed_dir = logs.with_file_name(REMOVED_LOGS);
    let mut report = RecheckReport::default();
    let mut handled = std::collections::HashSet::new();

    for (id, file) in &replay_by_id {
        let kept = [log_file(logs, id), logs.join(format!("{id}.pack"))];
        let has_log = logs_ok && kept.iter().any(|f| crate::own::file(f));
        let needs_seen = seen.has(id) && !seen.not_random(id);
        if !(needs_seen || has_log) {
            continue;
        }
        let finished = replay::read(file).ok().and_then(|(arena, stream)| Some((arena, replay::results(&stream)?)));
        if let Some((arena, results)) = finished {
            handled.insert(id.clone());
            if !crate::arena::recorded_json(&arena) {
                if !seen.redo(&arena, &results, id) || !seen.not_random(id) {
                    seen.mark_not_random(id);
                }
                for f in kept.iter().filter(|f| logs_ok && crate::own::file(f)) {
                    if let Err(e) = move_to_backup(f, &removed_dir) {
                        eprintln!("{id}: 不该记的局没移走: {e}");
                        report.move_failed = true;
                    } else {
                        invalidate_log_cache(logs, id);
                    }
                }
                eprintln!("{id}: 结算说这局是{}，移到备份目录", unrecorded_label(&arena));
                report.removed.push(id.clone());
            } else if needs_seen && !crate::arena::random_json(&arena) && (!seen.redo(&arena, &results, id) || !seen.not_random(id)) {
                seen.mark_not_random(id);
            }
        }
    }

    if logs_ok {
        for id in log_ids(logs) {
            if handled.contains(&id) {
                continue;
            }
            let Some(battle) = first_battle(logs, &id) else { continue };
            if !battle_recorded(&battle) {
                for f in [log_file(logs, &id), logs.join(format!("{id}.pack"))].iter().filter(|f| crate::own::file(f)) {
                    if let Err(e) = move_to_backup(f, &removed_dir) {
                        eprintln!("{id}: 不该记的局没移走: {e}");
                        report.move_failed = true;
                    }
                }
                seen.mark_not_random(&id);
                eprintln!("{id}: 日志显示这局不该记（模式 {}），移到备份目录", battle["mode"].as_str().unwrap_or("未知"));
                report.removed.push(id);
            } else if battle["mode"].as_str() == Some("pvp") {
                report.undecidable.push(id);
            }
        }
    }

    report.removed.sort();
    report.undecidable.sort();
    if !report.undecidable.is_empty() {
        eprintln!(
            "模式复查：{} 局随机战已无录像，分不出是不是训练房，原样保留：{}",
            report.undecidable.len(),
            report.undecidable.join("、")
        );
    }
    report
}

fn civil_secs(y: i64, m: i64, d: i64, hh: i64, mm: i64, ss: i64) -> Option<i64> {
    crate::civil::unix(y, m, d, hh, mm, ss)
}

/// Parses `"YYYYMMDD_HHMMSS"` (log id) or `"DD.MM.YYYY HH:MM:SS"` (`BattleView::date_time`) to civil seconds since epoch.
pub fn parse_battle_time(s: &str) -> Option<i64> {
    let s = s.trim();
    if s.len() == 15 && s.as_bytes()[8] == b'_' && s.bytes().enumerate().all(|(i, b)| i == 8 || b.is_ascii_digit()) {
        return civil_secs(
            s[0..4].parse().ok()?,
            s[4..6].parse().ok()?,
            s[6..8].parse().ok()?,
            s[9..11].parse().ok()?,
            s[11..13].parse().ok()?,
            s[13..15].parse().ok()?,
        );
    }
    let p: Vec<&str> = s.split(['.', ' ', ':']).collect();
    if p.len() == 6 && p.iter().all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit())) {
        return civil_secs(p[2].parse().ok()?, p[1].parse().ok()?, p[0].parse().ok()?, p[3].parse().ok()?, p[4].parse().ok()?, p[5].parse().ok()?);
    }
    None
}

#[derive(Debug, Clone)]
pub struct PastPlayer {
    pub account: i64,
    pub ship: String,
    pub won: bool,
    pub damage: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct PastBattle {
    pub id: String,
    pub start_secs: i64,
    pub end_secs: i64,
    pub players: Vec<PastPlayer>,
}

/// Battles from `log_dir` + `results_cache` that started within `window_secs` before `before_secs` and ended at or before it.
pub fn recent_battles(log_dir: &Path, results_cache: &Path, before_secs: i64, window_secs: i64) -> Vec<PastBattle> {
    let known: Map<String, Value> = std::fs::read_to_string(results_cache).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    let mut out = Vec::new();
    for id in log_ids(log_dir) {
        let Some(start_secs) = parse_battle_time(&id) else { continue };
        let Some(age) = before_secs.checked_sub(start_secs) else { continue };
        if age <= 0 || age > window_secs {
            continue;
        }
        let Some(res) = known.get(&id) else { continue };
        let Some(result) = res["result"].as_str() else { continue };
        let dur = res["duration"].as_i64().filter(|&d| d > 0).map_or(900, |d| d.min(86_400));
        let end_secs = start_secs.saturating_add(dur);
        if end_secs > before_secs {
            continue;
        }
        let Some(battle) = first_battle(log_dir, &id) else { continue };
        if !battle_recorded(&battle) || battle["mode"].as_str().is_some_and(|m| m != "pvp") || battle_has_bots(&battle) {
            continue;
        }
        let dmg: HashMap<i64, i64> = read_log(log_dir, &id)
            .and_then(|log| lines_back(&log).filter_map(|mut v| Some(v.get_mut("live")?.take())).find(|l| l["players"].as_array().is_some_and(|a| !a.is_empty())))
            .map(|live| {
                let settled = live["settled"] == true;
                live["players"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    // settled frames mark real damage with `exact: true`; unsettled frames drop `exact: false` while keeping legacy fixtures without `exact`
                    .filter(|p| if settled { p["exact"] == true } else { p["exact"] != false })
                    .filter_map(|p| Some((p["account"].as_i64()?, p["damage"].as_i64()?)))
                    .collect()
            })
            .unwrap_or_default();
        let mut list = Vec::new();
        for (side, is_ally) in [("allies", true), ("enemies", false)] {
            for p in battle[side]["players"].as_array().into_iter().flatten() {
                let Some(acc) = p["account_id"].as_str().and_then(|s| s.parse::<i64>().ok()).filter(|&a| a > 0) else { continue };
                let Some(ship) = p["ship"]["id"].as_str() else { continue };
                let won = matches!((result, is_ally), ("win", true) | ("loss", false));
                list.push(PastPlayer { account: acc, ship: ship.to_string(), won, damage: dmg.get(&acc).copied() });
            }
        }
        out.push(PastBattle { id, start_secs, end_secs, players: list });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn curve_of_one_battle() {
        let dir = std::env::temp_dir().join(format!("potato-radar-curve-{}", std::process::id()));
        let logs = dir.join("live-log");
        std::fs::create_dir_all(&logs).unwrap();
        let frame = |sec: &str, p: &str| format!("{{\"clock\":40.5,\"live\":{{\"stage\":0,\"sec\":{sec},\"p\":{p},\"score\":[300,null]}}}}\n");
        // before the start (no sec), two usable frames, after the end (no p), and a line cut off inside a character
        let mut log = format!("{{\"battle\":{{\"map\":\"x\"}}}}\n{}{}{}{}", frame("null", "0.5"), frame("2", "0.53"), frame("7", "0.61"), frame("12", "null")).into_bytes();
        log.extend("{\"clock\":41,\"live\":{\"sec\":17,\"p\":0.9,\"x\":\"舰".as_bytes().split_last().unwrap().1);
        std::fs::write(logs.join("20261210_144042.jsonl"), log).unwrap();
        std::fs::write(logs.join("20261210_150246.jsonl"), "{\"battle\":{}}\n").unwrap();
        std::fs::write(dir.join("20261210_160000.jsonl"), frame("1", "0.5")).unwrap(); // outside live-log
        let got = ["20261210_144042", "20261210_150246", "20261210_150247", "..\\20261210_160000", "../20261210_160000", "20261210-144042", "2026121_0144042", ""].map(|id| curve(&logs, id));
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(got[0], Some(vec![(2.0, 0.53), (7.0, 0.61)]));
        assert!(got[1..].iter().all(Option::is_none));
    }

    #[test]
    fn players_of_one_battle() {
        let dir = std::env::temp_dir().join(format!("potato-radar-players-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let frame = |players: &str| format!("{{\"clock\":40.5,\"live\":{{\"sec\":7{players}}}}}\n");
        let log = ["{\"battle\":{}}\n".into(), frame(r#","players":[{"account":1,"damage":5}]"#), frame(r#","players":[{"account":1,"damage":9}]"#), frame(r#","players":[]"#), "{\"clock\":41,\"li".into()].concat();
        std::fs::write(dir.join("20261211_085327.jsonl"), log).unwrap();
        std::fs::write(dir.join("20261210_144042.jsonl"), ["{\"battle\":{}}\n".into(), frame("")].concat()).unwrap(); // an old log
        let got = ["20261211_085327", "20261210_144042", "20261210_150247", "../20261211_085327"].map(|id| players(&dir, id));
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(got, [Some(json!([{ "account": 1, "damage": 9 }])), None, None, None]);
    }

    #[test]
    fn pulls_of_one_battle() {
        let dir = std::env::temp_dir().join(format!("potato-radar-pulls-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let frame = |pulls: &str| format!("{{\"clock\":40.5,\"live\":{{\"sec\":7{pulls}}}}}\n");
        let log = ["{\"battle\":{}}\n".into(), frame(r#","pulls":[{"account":1,"points":12.4}]"#), frame(r#","pulls":[]"#)].concat();
        std::fs::write(dir.join("20261220_120000.jsonl"), log).unwrap();
        std::fs::write(dir.join("20261215_120000.jsonl"), ["{\"battle\":{}}\n".into(), frame("")].concat()).unwrap();
        let got = ["20261220_120000", "20261215_120000", "../20261220_120000"].map(|id| pulls(&dir, id));
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(got, [Some(json!([{ "account": 1, "points": 12.4 }])), None, None]);
    }

    #[test]
    fn the_settled_frame_says_how_the_battle_ended() {
        let log = concat!(
            r#"{"battle":{}}"#, "\n",
            r#"{"clock":600.5,"live":{"stage":0,"sec":570,"p":0.4,"players":[{"account":1,"damage":1000},{"account":2,"damage":2000}]}}"#, "\n");
        let results = |winner: i64| json!({ "accountDBID": 1, "commonList": [0, 0, 0, winner, 0, 0, 0, 0, 600],
            "playersPublicInfo": { "1": [1, 1000, 0, 0, 0, 0, 1], "2": [2, 2000, 0, 0, 0, 0, 0] } });
        let result = |results: &Value| serde_json::from_str::<Value>(&settle(unsettled(log.as_bytes()).unwrap(), &Value::Null, &Value::Null, results, None).unwrap()).unwrap()["live"]["result"].clone();
        assert_eq!((result(&results(1)), result(&results(0)), result(&results(-1))), (json!("win"), json!("loss"), json!("draw")));
        // results with no winner in them: no result rather than a guess
        assert_eq!(result(&json!({ "playersPublicInfo": { "1": [1, 1000], "2": [2, 2000] } })), Value::Null);
    }

    #[test]
    fn a_settled_log_ends_with_the_real_damage() {
        let log = concat!(
            r#"{"battle":{}}"#, "\n",
            r#"{"clock":600.5,"live":{"stage":0,"sec":570,"p":0.4,"ship_weights":[1],"players":[{"account":1,"damage":1000,"sunk":200,"blame":[400.0,30000.0]},{"account":2,"damage":2000,"sunk":210,"blame":[400.0,30000.0]},{"account":3,"damage":500,"sunk":null,"blame":null},{"account":null,"damage":7,"sunk":null,"blame":null}]}}"#, "\n",
            r#"{"clock":605.5,"live":{"stage":3,"sec":null,"p":null,"players":[]}}"#, "\n");
        // results of a client whose experience column is not found: the damage alone. The 战犯 mark is judged again by
        let results = json!({ "playersPublicInfo": { "1": [1, 1000], "2": [2, 2000], "3": [3, 90000] } });
        let line = settle(unsettled(log.as_bytes()).unwrap(), &Value::Null, &Value::Null, &results, None).unwrap();
        let mut got: Value = serde_json::from_str(&line).unwrap();
        for p in got["live"]["players"].as_array_mut().unwrap() {
            assert!(p.as_object_mut().unwrap().remove("xp").is_none_or(|xp| xp.is_null()));
        }
        assert_eq!((&got["clock"], &got["live"]["p"], &got["live"]["sec"], &got["live"]["ship_weights"]), (&json!(606.5), &Value::Null, &Value::Null, &json!([])));
        assert_eq!(got["live"]["players"], json!([
            { "account": 1, "damage": 1000, "exact": true, "sunk": 200, "blame": [400.0, 30000.0] },
            { "account": 2, "damage": 2000, "exact": true, "sunk": 210, "blame": [400.0, 30000.0] },
            { "account": 3, "damage": 90000, "exact": true, "sunk": null, "blame": null },
            { "account": null, "damage": 7, "sunk": null, "blame": null }]));
        // nothing more to add to it until a program knows that client's experience
        let again = || unsettled(format!("{log}{line}\n").as_bytes()).unwrap();
        assert!(settle(again(), &Value::Null, &Value::Null, &results, None).is_none());

        // with the experience: the results' own times and experience for everyone
        let row = |account: i64, team: i64, damage: i64, xp: i64, sunk: f64| {
            let mut r = vec![json!(0); 23];
            (r[0], r[6], r[9], r[12]) = (account.into(), team.into(), damage.into(), xp.into());
            (r[13], r[21], r[22]) = ((if team == 0 { xp * 3 / 2 } else { xp }).into(), json!(false), sunk.into());
            r
        };
        let results = json!({ "commonList": [0, 0, 0, 0], "playersPublicInfo": {
            "1": row(1, 0, 1000, 420, 240.4), "2": row(2, 0, 2000, 398, 240.0), "3": row(3, 1, 90000, 10, 300.0), "4": row(4, 1, 5, 10, 421.0), "5": row(5, 1, 5, 12, 100.0) } });
        let mut last = again();
        last["live"]["players"].as_array_mut().unwrap().extend([4, 5].map(|a| json!({ "account": a, "damage": 5, "sunk": null, "blame": null })));
        // a clan battle's experience is not read: once settled, there is none to wait for
        let clan = settle(unsettled(log.as_bytes()).unwrap(), &json!({ "mode": "clan" }), &Value::Null, &results, None).unwrap();
        assert!(serde_json::from_str::<Value>(&clan).unwrap()["live"]["players"].as_array().unwrap().iter().all(|p| p["xp"].is_null()));
        let logged = |mode: &str| format!("{{\"battle\":{{\"mode\":\"{mode}\"}}}}\n{clan}\n");
        assert!(unsettled(logged("clan").as_bytes()).is_none() && unsettled(logged("pvp").as_bytes()).is_some());
        let line = settle(last, &Value::Null, &Value::Null, &results, None).unwrap();
        let got: Value = serde_json::from_str(&line).unwrap();
        let of = |key: &str| got["live"]["players"].as_array().unwrap().iter().map(|p| p[key].clone()).collect::<Vec<_>>();
        assert_eq!(got["clock"], json!(607.5));
        assert_eq!(of("sunk"), [json!(240), json!(240), json!(300), Value::Null, json!(421), json!(100)]);
        assert_eq!(of("xp"), [json!(420), json!(398), json!(10), Value::Null, json!(10), json!(12)]);
        // these rows are not laid out as 15.2 to 15.11 are: no spotting damage is read from them
        assert!(of("spot").iter().all(Value::is_null));

        // the known layout: base experience 23 columns before the damage, spotting damage 14 before it
        let row = |account: i64, team: i64, damage: i64, xp: i64, spot: i64| {
            let mut r = vec![json!(0); 40];
            (r[0], r[6], r[10], r[11], r[19], r[33]) = (account.into(), team.into(), xp.into(), (if team == 0 { xp * 3 / 2 } else { xp }).into(), spot.into(), damage.into());
            r
        };
        let results = json!({ "commonList": [0, 0, 0, 0], "playersPublicInfo": { "1": row(1, 0, 1000, 420, 31000), "2": row(2, 0, 2000, 398, 0), "3": row(3, 1, 90000, 10, 7) } });
        let got: Value = serde_json::from_str(&settle(unsettled(log.as_bytes()).unwrap(), &Value::Null, &Value::Null, &results, None).unwrap()).unwrap();
        let spot: Vec<_> = got["live"]["players"].as_array().unwrap().iter().map(|p| p["spot"].clone()).collect();
        assert_eq!(spot, [json!(31000), json!(0), json!(7), Value::Null]);
        // and a packed log gives it back
        let unpacked = crate::log_pack::unpack(&crate::log_pack::pack(format!("{log}{got}\n").as_bytes()).unwrap()).unwrap();
        let last: Value = serde_json::from_slice(unpacked.split(|b| *b == b'\n').rfind(|l| !l.is_empty()).unwrap()).unwrap();
        assert_eq!(last["live"]["players"][0]["spot"], json!(31000));

        // now it is settled for good; and without players there is nothing to settle
        assert!(unsettled(format!("{log}{line}\n").as_bytes()).is_none());
        assert!(unsettled(b"{\"battle\":{}}\n{\"clock\":1,\"live\":{\"p\":0.5}}\n").is_none());
    }

    /// Lesta's results have nobody's damage but the user's: an enemy the client had in sight long enough
    /// (`lesta::SIGHTED`) gets what it saw as his real damage; the rest keep theirs, not exact.
    #[test]
    fn a_lesta_enemy_seen_long_enough_is_settled_exact() {
        let log = concat!(
            r#"{"battle":{}}"#, "\n",
            r#"{"clock":600.5,"live":{"stage":0,"sec":570,"p":0.4,"players":[{"account":1,"damage":41109,"exact":true,"credit":0},{"account":2,"damage":30001,"credit":0},{"account":3,"damage":50001,"credit":2000},{"account":4,"damage":1001,"credit":0}]}}"#, "\n");
        let mut rows = serde_json::Map::new();
        for (account, team, xp) in [(1i64, 0i64, 900), (2, 0, 800), (3, 1, 700), (4, 1, 600)] {
            let mut r = vec![json!(0); 124];
            (r[0], r[6], r[20], r[29], r[31], r[32]) = (json!(account), json!(team), json!(600.0), json!(true), json!(xp), json!(if team == 0 { xp * 3 / 2 } else { xp }));
            rows.insert(account.to_string(), Value::from(r));
        }
        let mut results = json!({ "accountDBID": 1, "commonList": [0, 0, 0, 0], "playersPublicInfo": rows });
        results[crate::live::lesta::SIGHTED] = json!({ "3": 52000 });
        let got: Value = serde_json::from_str(&settle(unsettled(log.as_bytes()).unwrap(), &Value::Null, &Value::Null, &results, None).unwrap()).unwrap();
        let of = |key: &str| got["live"]["players"].as_array().unwrap().iter().map(|p| p[key].clone()).collect::<Vec<_>>();
        assert_eq!(of("damage"), [json!(41109), json!(30001), json!(52000), json!(1001)]);
        assert_eq!(of("exact"), [json!(true), Value::Null, json!(true), Value::Null]);
        assert_eq!(of("credit"), [json!(0), json!(0), json!(0), json!(0)]);
        assert_eq!(of("xp"), [json!(900), json!(800), json!(700), json!(600)]);
    }

    /// The user's own damage settled from his full row (blind review 2026-12-18: the live number stayed, while recent.jsonl
    /// and seen.jsonl had the results').
    #[test]
    fn audit_b18_4_a_lesta_settle_takes_the_own_damage_from_the_full_row() {
        let log = concat!(
            r#"{"battle":{}}"#, "\n",
            r#"{"clock":600.5,"live":{"stage":0,"sec":570,"p":0.4,"players":[{"account":1,"damage":39000,"exact":false,"credit":1500},{"account":2,"damage":30001,"credit":0},{"account":3,"damage":50001,"credit":2000},{"account":4,"damage":1001,"credit":0}]}}"#, "\n");
        let arena = json!({ "clientVersionFromXml": "26,12,0,8873943", "clientVersionFromExe": "26,12,0,8873943" });
        assert!(crate::live::lesta::is(&arena));
        let mut rows = serde_json::Map::new();
        for (account, team, xp) in [(1i64, 0i64, 900), (2, 0, 800), (3, 1, 700), (4, 1, 600)] {
            let mut r = vec![json!(0); 124];
            (r[0], r[6], r[20], r[29], r[31], r[32]) = (json!(account), json!(team), json!(600.0), json!(true), json!(xp), json!(if team == 0 { xp * 3 / 2 } else { xp }));
            rows.insert(account.to_string(), Value::from(r));
        }
        let mut full = vec![json!(0); 602];
        full[127] = json!(45678);
        let mut results = json!({ "accountDBID": 1, "commonList": [0, 0, 0, 0], "playersPublicInfo": rows, "fullDataList": full });
        results[crate::live::lesta::SIGHTED] = json!({ "3": 52000 });
        let got: Value = serde_json::from_str(&settle(unsettled(log.as_bytes()).unwrap(), &Value::Null, &arena, &results, None).unwrap()).unwrap();
        let of = |v: &Value, key: &str| v["live"]["players"].as_array().unwrap().iter().map(|p| p[key].clone()).collect::<Vec<_>>();
        assert_eq!(of(&got, "damage"), [json!(45678), json!(30001), json!(52000), json!(1001)]);
        assert_eq!(of(&got, "exact"), [json!(true), Value::Null, json!(true), Value::Null]);
        assert_eq!(of(&got, "credit"), [json!(0), json!(0), json!(0), json!(0)]);
        assert_eq!(of(&got, "xp"), [json!(900), json!(800), json!(700), json!(600)]);

        // wrong fullDataList length: own player keeps his live values
        results["fullDataList"].as_array_mut().unwrap().truncate(601);
        let short: Value = serde_json::from_str(&settle(unsettled(log.as_bytes()).unwrap(), &Value::Null, &arena, &results, None).unwrap()).unwrap();
        assert_eq!(of(&short, "damage"), [json!(39000), json!(30001), json!(52000), json!(1001)]);
        assert_eq!(of(&short, "exact"), [json!(false), Value::Null, json!(true), Value::Null]);
        assert_eq!(of(&short, "credit"), [json!(1500), json!(0), json!(0), json!(0)]);

        // missing fullDataList: own player also keeps his live values
        results.as_object_mut().unwrap().remove("fullDataList");
        let missing: Value = serde_json::from_str(&settle(unsettled(log.as_bytes()).unwrap(), &Value::Null, &arena, &results, None).unwrap()).unwrap();
        assert_eq!(of(&missing, "damage"), [json!(39000), json!(30001), json!(52000), json!(1001)]);
        assert_eq!(of(&missing, "exact"), [json!(false), Value::Null, json!(true), Value::Null]);
        assert_eq!(of(&missing, "credit"), [json!(1500), json!(0), json!(0), json!(0)]);
    }

    #[test]
    fn audit_b18_8_a_negative_sighted_value_is_not_settled() {
        let log = concat!(
            r#"{"battle":{}}"#, "\n",
            r#"{"clock":600.5,"live":{"stage":0,"sec":570,"p":0.4,"players":[{"account":1,"damage":39000,"exact":false,"credit":100},{"account":2,"damage":1000,"exact":false,"credit":300},{"account":3,"damage":2000,"exact":false,"credit":400},{"account":4,"damage":3000,"exact":false,"credit":500},{"account":5,"damage":4000,"exact":false,"credit":600}]}}"#, "\n");
        let arena = json!({ "clientVersionFromXml": "26,12,0,8873943", "clientVersionFromExe": "26,12,0,8873943" });
        let mut rows = serde_json::Map::new();
        for (account, team, xp) in [(1i64, 0i64, 900), (2, 0, 800), (3, 1, 700), (4, 1, 600), (5, 1, 500)] {
            let mut r = vec![json!(0); 124];
            (r[0], r[6], r[20], r[29], r[31], r[32]) = (json!(account), json!(team), json!(600.0), json!(true), json!(xp), json!(if team == 0 { xp * 3 / 2 } else { xp }));
            rows.insert(account.to_string(), Value::from(r));
        }
        let mut results = json!({ "accountDBID": 1, "commonList": [0, 0, 0, 0], "playersPublicInfo": rows });
        results[crate::live::lesta::SIGHTED] = json!({ "2": -500, "3": 4_294_967_296u64, "4": 12.5, "5": 52000 });
        let got: Value = serde_json::from_str(&settle(unsettled(log.as_bytes()).unwrap(), &Value::Null, &arena, &results, None).unwrap()).unwrap();
        let of = |key: &str| got["live"]["players"].as_array().unwrap().iter().map(|p| p[key].clone()).collect::<Vec<_>>();
        assert_eq!(of("damage"), [json!(39000), json!(1000), json!(2000), json!(3000), json!(52000)]);
        assert_eq!(of("exact"), [json!(false), json!(false), json!(false), json!(false), json!(true)]);
        assert_eq!(of("credit"), [json!(100), json!(300), json!(400), json!(500), json!(0)]);
    }

    #[test]
    fn audit_b18_11_a_lesta_settle_guesses_no_damage_column() {
        let log = concat!(
            r#"{"battle":{}}"#, "\n",
            r#"{"clock":600.5,"live":{"stage":0,"sec":570,"p":0.4,"players":[{"account":1,"damage":500,"exact":false,"credit":100},{"account":2,"damage":600,"credit":200},{"account":3,"damage":100,"credit":300},{"account":4,"damage":200,"credit":400}]}}"#, "\n");
        let arena = json!({ "clientVersionFromXml": "26,12,0,8873943", "clientVersionFromExe": "26,12,0,8873943" });
        let trap_dmg = 31 + crate::review::KNOWN;
        let trap_spot = trap_dmg - crate::review::SPOT_BACK;
        let mut rows = serde_json::Map::new();
        for (account, team, xp, fake_dmg) in [(1i64, 0i64, 900, 500), (2, 0, 800, 600), (3, 1, 700, 99999), (4, 1, 600, 88888)] {
            let mut r = vec![json!(0); 124];
            (r[0], r[6], r[20], r[29], r[31], r[32]) = (json!(account), json!(team), json!(600.0), json!(true), json!(xp), json!(if team == 0 { xp * 3 / 2 } else { xp }));
            r[trap_spot] = json!(12345);
            r[trap_dmg] = json!(fake_dmg);
            rows.insert(account.to_string(), Value::from(r));
        }
        let mut full = vec![json!(0); 602];
        full[127] = json!(45678);
        let mut results = json!({ "accountDBID": 1, "commonList": [0, 0, 0, 0], "playersPublicInfo": rows, "fullDataList": full });
        results[crate::live::lesta::SIGHTED] = json!({ "4": 7777 });
        let seen = [(1, 500), (2, 600), (3, 100), (4, 200)];
        assert!(replay::final_damage(&results, &seen).is_some());
        assert!(replay::final_spot(&results, &seen).is_some());
        let got: Value = serde_json::from_str(&settle(unsettled(log.as_bytes()).unwrap(), &Value::Null, &arena, &results, None).unwrap()).unwrap();
        let of = |key: &str| got["live"]["players"].as_array().unwrap().iter().map(|p| p[key].clone()).collect::<Vec<_>>();
        assert_eq!(of("damage"), [json!(45678), json!(600), json!(100), json!(7777)]);
        assert_eq!(of("exact"), [json!(true), Value::Null, Value::Null, json!(true)]);
        assert_eq!(of("credit"), [json!(0), json!(200), json!(300), json!(0)]);
        assert_eq!(of("spot"), [Value::Null, Value::Null, Value::Null, Value::Null]);
    }

    #[test]
    fn audit_b18_15_settle_never_gives_an_ally_sighted_damage() {
        let log = concat!(
            r#"{"battle":{}}"#, "\n",
            r#"{"clock":600.5,"live":{"stage":0,"sec":570,"p":0.4,"players":[{"account":1,"damage":1000,"exact":false,"credit":100},{"account":2,"damage":2000,"exact":false,"credit":200},{"account":3,"damage":3000,"exact":false,"credit":300},{"account":4,"damage":4000,"exact":false,"credit":400}]}}"#, "\n");
        let arena = json!({ "clientVersionFromXml": "26,12,0,8873943", "clientVersionFromExe": "26,12,0,8873943" });
        let mut rows = serde_json::Map::new();
        for (account, team, xp) in [(1i64, 0i64, 900), (2, 0, 800), (3, 1, 700)] {
            let mut r = vec![json!(0); 124];
            (r[0], r[6], r[20], r[29], r[31], r[32]) = (json!(account), json!(team), json!(600.0), json!(true), json!(xp), json!(if team == 0 { xp * 3 / 2 } else { xp }));
            rows.insert(account.to_string(), Value::from(r));
        }
        let mut results = json!({ "accountDBID": 1, "commonList": [0, 0, 0, 0], "playersPublicInfo": rows });
        results[crate::live::lesta::SIGHTED] = json!({ "1": 11111, "2": 22222, "3": 33333, "4": 44444 });
        let got: Value = serde_json::from_str(&settle(unsettled(log.as_bytes()).unwrap(), &Value::Null, &arena, &results, None).unwrap()).unwrap();
        let of = |v: &Value, key: &str| v["live"]["players"].as_array().unwrap().iter().map(|p| p[key].clone()).collect::<Vec<_>>();
        // 1 (self, no fullDataList), 2 (ally), and 4 (unknown team) keep live values; only enemy 3 gets sighted damage
        assert_eq!(of(&got, "damage"), [json!(1000), json!(2000), json!(33333), json!(4000)]);
        assert_eq!(of(&got, "exact"), [json!(false), json!(false), json!(true), json!(false)]);
        assert_eq!(of(&got, "credit"), [json!(100), json!(200), json!(0), json!(400)]);

        // missing accountDBID: own team unknown, nobody gets sighted damage
        let mut no_me = results.clone();
        no_me.as_object_mut().unwrap().remove("accountDBID");
        let got_no_me: Value = serde_json::from_str(&settle(unsettled(log.as_bytes()).unwrap(), &Value::Null, &arena, &no_me, None).unwrap()).unwrap();
        assert_eq!(of(&got_no_me, "damage"), [json!(1000), json!(2000), json!(3000), json!(4000)]);
        assert_eq!(of(&got_no_me, "exact"), [json!(false), json!(false), json!(false), json!(false)]);

        // teams supplied only in the frame's players when playersPublicInfo rows lack them
        let frame_log = concat!(
            r#"{"battle":{}}"#, "\n",
            r#"{"clock":600.5,"live":{"stage":0,"sec":570,"p":0.4,"players":[{"account":1,"team":0,"damage":1000,"exact":false,"credit":100},{"account":2,"team":0,"damage":2000,"exact":false,"credit":200},{"account":3,"team":1,"damage":3000,"exact":false,"credit":300},{"account":4,"damage":4000,"exact":false,"credit":400}]}}"#, "\n");
        let mut frame_results = json!({ "accountDBID": 1, "playersPublicInfo": { "99": [99] } });
        frame_results[crate::live::lesta::SIGHTED] = json!({ "1": 11111, "2": 22222, "3": 33333, "4": 44444 });
        let got_frame: Value = serde_json::from_str(&settle(unsettled(frame_log.as_bytes()).unwrap(), &Value::Null, &arena, &frame_results, None).unwrap()).unwrap();
        assert_eq!(of(&got_frame, "damage"), [json!(1000), json!(2000), json!(33333), json!(4000)]);
        assert_eq!(of(&got_frame, "exact"), [json!(false), json!(false), json!(true), json!(false)]);
        assert_eq!(of(&got_frame, "credit"), [json!(100), json!(200), json!(0), json!(400)]);
    }

    #[test]
    fn audit_b18_17_a_lesta_battle_without_experience_still_settles() {
        let log = concat!(
            r#"{"battle":{}}"#, "\n",
            r#"{"clock":600.5,"live":{"stage":0,"sec":570,"p":0.4,"players":[{"account":1,"damage":15000,"exact":false,"credit":100},{"account":2,"damage":20000,"exact":false,"credit":200},{"account":3,"damage":30000,"exact":false,"credit":300}]}}"#, "\n");
        let arena = json!({ "clientVersionFromXml": "26,12,0,8873943", "clientVersionFromExe": "26,12,0,8873943" });
        let mut rows = serde_json::Map::new();
        for (account, team, alive, life) in [(1i64, 0i64, true, 600.0), (2, 0, false, 312.4), (3, 1, true, 600.0)] {
            let mut r = vec![json!(0); 124];
            (r[0], r[6], r[20], r[29]) = (json!(account), json!(team), json!(life), json!(alive));
            rows.insert(account.to_string(), Value::from(r));
        }
        // draw (winner = -1 -> final_xp is None) and no fullDataList (own_damage is None)
        let mut results = json!({ "accountDBID": 1, "commonList": [0, 0, 0, -1], "playersPublicInfo": rows });
        results[crate::live::lesta::SIGHTED] = json!({ "3": 52000 });
        let line = settle(unsettled(log.as_bytes()).unwrap(), &Value::Null, &arena, &results, None).unwrap();
        let got: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(got["live"]["settled"], json!(true));
        let of = |key: &str| got["live"]["players"].as_array().unwrap().iter().map(|p| p[key].clone()).collect::<Vec<_>>();
        assert_eq!(of("damage"), [json!(15000), json!(20000), json!(52000)]);
        assert_eq!(of("exact"), [json!(false), json!(false), json!(true)]);
        assert_eq!(of("credit"), [json!(100), json!(200), json!(0)]);
        assert_eq!(of("sunk"), [Value::Null, json!(312), Value::Null]);
        assert!(of("xp").iter().all(Value::is_null));

        // settled once without xp: settling again without xp stays guarded
        let again = unsettled(format!("{log}{line}\n").as_bytes()).unwrap();
        assert!(settle(again, &Value::Null, &arena, &results, None).is_none());

        // WG without damage, xp, or own_damage still waits
        assert!(settle(unsettled(log.as_bytes()).unwrap(), &Value::Null, &Value::Null, &results, None).is_none());
    }

    fn lesta_replay(arena: &Value, results: Option<&Value>) -> Vec<u8> {
        const EMPTY_STREAM: [u8; 8] = [0x77, 0x73, 0x6a, 0xe7, 0x42, 0xfc, 0xe1, 0x50];
        let arena_bytes = serde_json::to_vec(arena).unwrap();
        let results_bytes = results.map(|r| serde_json::to_vec(r).unwrap()).unwrap_or_default();
        let mut out = vec![0x12, 0x32, 0x34, 0x11];
        out.extend_from_slice(&3u32.to_le_bytes());
        for b in [&arena_bytes[..], &results_bytes[..], b"7.123"] {
            out.extend_from_slice(&(b.len() as u32).to_le_bytes());
            out.extend_from_slice(b);
        }
        out.extend_from_slice(&8u32.to_le_bytes());
        out.extend_from_slice(&8u32.to_le_bytes());
        out.extend_from_slice(&EMPTY_STREAM);
        out
    }

    #[test]
    fn audit_b18_18_poll_skips_add_sighted_for_unrecorded_battles() {
        let dir = std::env::temp_dir().join(format!("potato-radar-b18-18-{}", std::process::id()));
        let (logs, replays) = (dir.join("live-log"), dir.join("replays"));
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::create_dir_all(&replays).unwrap();
        let log = "{\"battle\":{\"mode\":\"pvp\"}}\n{\"clock\":600.5,\"live\":{\"stage\":0,\"sec\":570,\"p\":0.4,\"players\":[{\"account\":1,\"damage\":1000}]}}\n";

        let unrecorded_id = "20261218_010000";
        std::fs::write(log_file(&logs, unrecorded_id), log).unwrap();
        std::fs::write(replays.join(format!("{unrecorded_id}_PASB740-New-Jersey_00_CO_ocean.korablireplay")), replay::training_room(true)).unwrap();

        let mut settler = Settler::new(logs.clone(), replays.clone(), None).with_defs(dir.join("defs"));
        let called = std::cell::Cell::new(false);
        assert!(settler.poll_with(|_, _, _, _| called.set(true)).is_none());
        assert!(!called.get(), "add_sighted should not run for unrecorded battles");
        assert!(!log_file(&logs, unrecorded_id).exists(), "unrecorded battle log should be removed");

        // Now a recorded Lesta random battle (commonList[5] = 0 -> "pvp")
        let recorded_id = "20261218_020000";
        let arena = json!({
            "clientVersionFromXml": "26,12,0,8873943",
            "playerName": "a",
            "vehicles": [{"id": 1, "name": "a", "relation": 0, "shipId": 1}],
            "matchGroup": "pvp",
            "playersPerTeam": 12
        });
        let mut row = vec![json!(0); 124];
        (row[0], row[6]) = (json!(1), json!(0));
        let results = json!({
            "arenaUniqueID": 1,
            "accountDBID": 1,
            "commonList": [1, 4622, 1797344620, 0, 9, 0],
            "playersPublicInfo": { "1": row }
        });
        let pvp_replay = lesta_replay(&arena, Some(&results));
        std::fs::write(log_file(&logs, recorded_id), log).unwrap();
        std::fs::write(replays.join(format!("{recorded_id}_PASB740-New-Jersey_00_CO_ocean.korablireplay")), pvp_replay).unwrap();

        settler.looked = None;
        let settled = settler.poll_with(|_, _, _, _| called.set(true));
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(called.get(), "add_sighted should run for recorded battles");
        assert_eq!(settled.map(|(id, _)| id), Some(recorded_id.to_string()));
    }

    #[test]
    fn audit_b18_21_a_battle_the_seen_table_keeps_gets_sighted() {
        let dir = std::env::temp_dir().join(format!("potato-radar-b18-21-{}", std::process::id()));
        let (logs, replays) = (dir.join("live-log"), dir.join("replays"));
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::create_dir_all(&replays).unwrap();
        let log = "{\"battle\":{\"mode\":\"pvp\"}}\n{\"clock\":600.5,\"live\":{\"stage\":0,\"sec\":570,\"p\":0.4,\"players\":[{\"account\":1,\"damage\":1000}]}}\n";
        let mut row = vec![json!(0); 124];
        (row[0], row[6]) = (json!(1), json!(0));
        let results = json!({
            "arenaUniqueID": 1,
            "accountDBID": 1,
            "commonList": [1, 4622, 1797344620, 0, 9, 0],
            "playersPublicInfo": { "1": row }
        });

        let mut settler = Settler::new(logs.clone(), replays.clone(), None).with_defs(dir.join("defs"));
        let called = std::cell::Cell::new(false);

        // 1) Random battle with bots: not recorded, yet kept by seen table -> add_sighted must still run
        let bot_id = "20261218_030000";
        let bot_arena = json!({
            "clientVersionFromXml": "26,12,0,8873943",
            "playerName": "a",
            "vehicles": [
                {"id": 1, "name": "a", "relation": 0, "shipId": 1},
                {"id": 2, "name": ":Bot_01:", "relation": 2, "shipId": 1}
            ],
            "matchGroup": "pvp",
            "playersPerTeam": 12
        });
        std::fs::write(log_file(&logs, bot_id), log).unwrap();
        std::fs::write(replays.join(format!("{bot_id}_PASB740-New-Jersey_00_CO_ocean.korablireplay")), lesta_replay(&bot_arena, Some(&results))).unwrap();
        let bot_settled = settler.poll_with(|_, _, _, _| called.set(true));
        let bot_called = called.replace(false);
        let bot_log_exists = log_file(&logs, bot_id).exists();

        // 2) Recorded random battle: add_sighted runs and the log settles
        let recorded_id = "20261218_040000";
        let human_arena = json!({
            "clientVersionFromXml": "26,12,0,8873943",
            "playerName": "a",
            "vehicles": [{"id": 1, "name": "a", "relation": 0, "shipId": 1}],
            "matchGroup": "pvp",
            "playersPerTeam": 12
        });
        std::fs::write(log_file(&logs, recorded_id), log).unwrap();
        std::fs::write(replays.join(format!("{recorded_id}_PASB740-New-Jersey_00_CO_ocean.korablireplay")), lesta_replay(&human_arena, Some(&results))).unwrap();
        settler.looked = None;
        let rec_settled = settler.poll_with(|_, _, _, _| called.set(true));
        let rec_called = called.replace(false);

        let room_id = "20261218_050000";
        std::fs::write(log_file(&logs, room_id), log).unwrap();
        std::fs::write(replays.join(format!("{room_id}_PASB740-New-Jersey_00_CO_ocean.korablireplay")), replay::training_room(true)).unwrap();
        settler.looked = None;
        let room_settled = settler.poll_with(|_, _, _, _| called.set(true));
        let room_called = called.get();
        let room_log_exists = log_file(&logs, room_id).exists();

        std::fs::remove_dir_all(&dir).unwrap();
        assert!(bot_called, "add_sighted must run for random battles with bots");
        assert!(bot_settled.is_none());
        assert!(!bot_log_exists);
        assert!(rec_called, "add_sighted must run for recorded random battles");
        assert_eq!(rec_settled.map(|(id, _)| id), Some(recorded_id.to_string()));
        assert!(!room_called, "add_sighted must not run for training rooms");
        assert!(room_settled.is_none());
        assert!(!room_log_exists);
    }

    #[test]
    fn audit_b18_22_a_lesta_packet_without_rows_does_not_settle() {
        let log = concat!(
            r#"{"battle":{}}"#, "\n",
            r#"{"clock":600.5,"live":{"stage":0,"sec":570,"p":0.4,"players":[{"account":1,"damage":39000,"exact":false,"credit":1500},{"account":2,"damage":30001,"credit":0}]}}"#, "\n");
        let arena = json!({ "clientVersionFromXml": "26,12,0,8873943", "clientVersionFromExe": "26,12,0,8873943" });
        let full = vec![json!(0); 602];
        let mut missing_info = json!({ "accountDBID": 1, "commonList": [0, 0, 0, 0], "fullDataList": full });
        missing_info[crate::live::lesta::SIGHTED] = json!({ "2": 52000 });
        assert!(settle(unsettled(log.as_bytes()).unwrap(), &Value::Null, &arena, &missing_info, None).is_none());

        for bad_info in [json!({}), Value::Null, json!([]), json!({ "1": null })] {
            let mut results = missing_info.clone();
            results["playersPublicInfo"] = bad_info;
            assert!(settle(unsettled(log.as_bytes()).unwrap(), &Value::Null, &arena, &results, None).is_none());
        }

        let mut row = vec![json!(0); 124];
        (row[0], row[6], row[20], row[29]) = (json!(1), json!(0), json!(600.0), json!(true));
        let valid = json!({ "accountDBID": 1, "commonList": [0, 0, 0, -1], "playersPublicInfo": { "1": row } });
        assert!(settle(unsettled(log.as_bytes()).unwrap(), &Value::Null, &arena, &valid, None).is_some());
    }

    #[test]
    fn audit_b18_24_a_wg_battle_never_reads_a_full_row() {
        let log = concat!(
            r#"{"battle":{}}"#, "\n",
            r#"{"clock":600.5,"live":{"stage":0,"sec":570,"p":0.4,"players":[{"account":1,"damage":39000,"exact":false,"credit":1500},{"account":2,"damage":30001,"credit":0},{"account":3,"damage":1000,"credit":0}]}}"#, "\n");
        let wg_arena = json!({ "clientVersionFromXml": "15,11,0,1", "clientVersionFromExe": "15,11,0,1" });
        let lesta_arena = json!({ "clientVersionFromXml": "26,12,0,8873943", "clientVersionFromExe": "26,12,0,8873943" });
        assert!(!crate::live::lesta::is(&wg_arena));

        let mut rows = serde_json::Map::new();
        for (account, team, xp) in [(1i64, 0i64, 900), (2, 0, 800), (3, 1, 700)] {
            let mut r = vec![json!(0); 124];
            (r[0], r[6], r[20], r[29], r[31], r[32]) = (json!(account), json!(team), json!(600.0), json!(true), json!(xp), json!(if team == 0 { xp * 3 / 2 } else { xp }));
            rows.insert(account.to_string(), Value::from(r));
        }
        let mut full = vec![json!(0); 602];
        full[127] = json!(45678);
        let results = json!({ "accountDBID": 1, "commonList": [0, 0, 0, 0], "playersPublicInfo": rows, "fullDataList": full });

        assert_eq!(own_damage(&wg_arena, &results), None);
        assert_eq!(own_damage(&lesta_arena, &results), Some((1, 45678)));

        let settled: Value = serde_json::from_str(&settle(unsettled(log.as_bytes()).unwrap(), &Value::Null, &wg_arena, &results, None).unwrap()).unwrap();
        let me = &settled["live"]["players"][0];
        assert_eq!((&me["damage"], &me["exact"], &me["credit"]), (&json!(39000), &json!(false), &json!(1500)));

        let mut no_xp = results.clone();
        no_xp["commonList"] = json!([0, 0, 0, -1]);
        assert!(settle(unsettled(log.as_bytes()).unwrap(), &Value::Null, &wg_arena, &no_xp, None).is_none());
    }

    /// A log folder of its own, and what writes a log into it whose last line is `age` seconds old.
    fn aged_logs(name: &str) -> (PathBuf, impl Fn(&str, &str, u64)) {
        let dir = std::env::temp_dir().join(format!("potato-radar-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let logs = dir.clone();
        (dir, move |id: &str, log: &str, age: u64| {
            let file = log_file(&logs, id);
            std::fs::write(&file, log).unwrap();
            std::fs::File::options().write(true).open(file).unwrap().set_modified(SystemTime::now() - Duration::from_secs(age)).unwrap();
        })
    }

    #[test]
    fn a_battle_its_results_say_is_not_kept_loses_its_log() {
        let dir = std::env::temp_dir().join(format!("potato-radar-settle-room-{}", std::process::id()));
        let (logs, replays) = (dir.join("live-log"), dir.join("replays"));
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::create_dir_all(&replays).unwrap();
        let log = "{\"battle\":{\"mode\":\"pvp\"}}\n{\"clock\":600.5,\"live\":{\"stage\":0,\"sec\":570,\"p\":0.4,\"players\":[{\"account\":1,\"damage\":1000}]}}\n";
        for (id, over) in [("20261218_010000", true), ("20261218_020000", false)] {
            std::fs::write(log_file(&logs, id), log).unwrap();
            std::fs::write(replays.join(format!("{id}_PASB740-New-Jersey_00_CO_ocean.korablireplay")), replay::training_room(over)).unwrap();
        }
        let mut settler = Settler::new(logs.clone(), replays, None);
        assert!(settler.poll().is_none());
        let kept = ["20261218_010000", "20261218_020000"].map(|id| log_file(&logs, id).exists());
        std::fs::remove_dir_all(&dir).unwrap();
        // the one not over yet is a random battle as far as anyone knows
        assert_eq!(kept, [false, true]);
    }

    #[test]
    fn keep_unrecorded_leaves_non_recorded_log_in_place() {
        let dir = std::env::temp_dir().join(format!("potato-radar-settle-keep-{}", std::process::id()));
        let (logs, replays) = (dir.join("live-log"), dir.join("replays"));
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::create_dir_all(&replays).unwrap();
        let log = "{\"battle\":{\"mode\":\"pvp\"}}\n{\"clock\":600.5,\"live\":{\"stage\":0,\"sec\":570,\"p\":0.4,\"players\":[{\"account\":1,\"damage\":1000}]}}\n";
        let id = "20261218_030000";
        std::fs::write(log_file(&logs, id), log).unwrap();
        std::fs::write(replays.join(format!("{id}_PASB740-New-Jersey_00_CO_ocean.korablireplay")), replay::training_room(true)).unwrap();
        let mut settler = Settler::new(logs.clone(), replays, None).keep_unrecorded(true);
        assert!(settler.poll().is_none());
        let kept = log_file(&logs, id).exists();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(kept);
    }

    #[test]
    fn keep_unrecorded_does_not_settle_non_recorded_battle_but_still_settles_recorded() {
        let dir = std::env::temp_dir().join(format!("potato-radar-settle-keep-mode-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (logs, replays) = (dir.join("live-log"), dir.join("replays"));
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::create_dir_all(&replays).unwrap();

        let row = |account: i64, team: i64, damage: i64, xp: i64, sunk: f64| {
            let mut r = vec![json!(0); 23];
            (r[0], r[6], r[9], r[12]) = (account.into(), team.into(), damage.into(), xp.into());
            (r[13], r[21], r[22]) = ((if team == 0 { xp * 3 / 2 } else { xp }).into(), json!(false), sunk.into());
            r
        };
        let players_public = json!({
            "1": row(1, 0, 1000, 420, 240.4),
            "2": row(2, 0, 2000, 398, 240.0),
            "3": row(3, 1, 90000, 10, 300.0),
        });

        // Case 1: non-recorded operation (mode pve, commonList[5] = 6)
        let op_id = "20261218_040000";
        let op_arena = json!({
            "clientVersionFromXml": "26,12,0,8873943",
            "playerName": "a",
            "vehicles": [{ "id": 1, "name": "a", "relation": 0, "shipId": 1 }],
            "matchGroup": "pve",
            "playersPerTeam": 7
        });
        let op_results = json!({
            "arenaUniqueID": 1,
            "accountDBID": 1,
            "commonList": [1, 4622, 1797344620, 0, 9, 6],
            "playersPublicInfo": players_public
        });
        let op_log = "{\"battle\":{\"mode\":\"pve\"}}\n{\"clock\":600.5,\"live\":{\"stage\":0,\"sec\":570,\"p\":0.4,\"players\":[{\"account\":1,\"damage\":1000,\"sunk\":null},{\"account\":2,\"damage\":2000,\"sunk\":null},{\"account\":3,\"damage\":500,\"sunk\":null}]}}\n";
        std::fs::write(log_file(&logs, op_id), op_log).unwrap();
        std::fs::write(replays.join(format!("{op_id}_op.korablireplay")), replay::with_results(&op_arena, &op_results)).unwrap();

        let mut settler = Settler::new(logs.clone(), replays.clone(), None).keep_unrecorded(true);
        let op_poll = settler.poll();
        let op_exists = log_file(&logs, op_id).exists();
        let op_after = std::fs::read_to_string(log_file(&logs, op_id)).unwrap_or_default();

        // Case 2: recorded random battle (mode pvp, playersPerTeam 12, commonList[5] = 0)
        let pvp_id = "20261218_050000";
        let pvp_arena = json!({
            "clientVersionFromXml": "26,12,0,8873943",
            "playerName": "a",
            "vehicles": [{ "id": 1, "name": "a", "relation": 0, "shipId": 1 }],
            "matchGroup": "pvp",
            "playersPerTeam": 12
        });
        let pvp_results = json!({
            "arenaUniqueID": 2,
            "accountDBID": 1,
            "commonList": [1, 4622, 1797344620, 0, 9, 0],
            "playersPublicInfo": players_public
        });
        let pvp_log = "{\"battle\":{\"mode\":\"pvp\"}}\n{\"clock\":600.5,\"live\":{\"stage\":0,\"sec\":570,\"p\":0.4,\"players\":[{\"account\":1,\"damage\":1000,\"sunk\":null},{\"account\":2,\"damage\":2000,\"sunk\":null},{\"account\":3,\"damage\":500,\"sunk\":null}]}}\n";
        std::fs::write(log_file(&logs, pvp_id), pvp_log).unwrap();
        std::fs::write(replays.join(format!("{pvp_id}_pvp.korablireplay")), replay::with_results(&pvp_arena, &pvp_results)).unwrap();

        let mut settler2 = Settler::new(logs.clone(), replays, None).keep_unrecorded(true);
        let pvp_poll = settler2.poll();
        let pvp_after = std::fs::read_to_string(log_file(&logs, pvp_id)).unwrap_or_default();

        let _ = std::fs::remove_dir_all(&dir);

        assert!(op_poll.is_none());
        assert!(op_exists);
        assert_eq!(op_after, op_log);

        let (got_id, line) = pvp_poll.expect("recorded battle should be settled");
        assert_eq!(got_id, pvp_id);
        let settled_frame: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(settled_frame["live"]["settled"], true);
        assert_eq!(pvp_after.lines().count(), 3);
    }

    #[test]
    fn battles_kept_by_their_header_are_told_again_once() {
        let dir = std::env::temp_dir().join(format!("potato-radar-recheck-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (logs, replays) = (dir.join("live-log"), dir.join("replays"));
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::create_dir_all(replays.join("15.11.0.0")).unwrap();
        let seen = crate::seen::Table::open(dir.join(crate::seen::FILE));
        // packed, settled: what the Settler no longer looks at; and one whose replay has no results yet
        for (id, over, ext) in [("20261215_211927", true, "pack"), ("20261216_000000", false, "jsonl")] {
            std::fs::write(logs.join(format!("{id}.{ext}")), "x").unwrap();
            std::fs::write(replays.join("15.11.0.0").join(format!("{id}_PASB740-New-Jersey_00_CO_ocean.korablireplay")), replay::training_room(over)).unwrap();
        }
        let first = recheck_modes(&logs, std::slice::from_ref(&replays), &seen);
        mark_modes_checked(&logs, &first);
        let left = ["20261215_211927.pack", "20261216_000000.jsonl"].map(|f| logs.join(f).exists());
        let backed_up = dir.join(REMOVED_LOGS).join("20261215_211927.pack").exists();
        std::fs::write(logs.join("20261215_211927.pack"), "x").unwrap();
        let second = recheck_modes(&logs, std::slice::from_ref(&replays), &seen);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!((first.removed, left, backed_up, second.removed), (vec!["20261215_211927".to_string()], [false, true], true, vec![]));
    }

    /// A clan battle's settled frame keeps it told man by man: the game deletes the replay, the log stays.
    #[test]
    fn a_clan_battle_is_told_from_its_settled_frame_packed_or_not() {
        use crate::clan::{Kind, Mark, Review, Row};
        let (dir, write) = aged_logs("clan");
        let torpedoed = Mark { kind: Kind::Torpedoed, share: 0.31, n: 2, cost: Some(-0.041_723_456_789), ..Default::default() };
        let row = |account: i64, damage: f64| Row { account, ship: 7, class: "Cruiser".into(), life: 600.0, shots: 200.0, damage, marks: vec![torpedoed.clone()], ..Default::default() };
        let told = |rows| Review { length: 900.0, my_team: 0, offset: 12.5, rows, torpedoes: [2, 0, 0], ammo: vec![(7, 1)] };
        let log = |mode: &str, told: &Review| {
            let last = json!({ "clock": 21.5, "live": { "players": [{ "account": 1, "damage": 25, "xp": 2500 }], "settled": true, "clan": told } });
            format!("{{\"battle\":{{\"mode\":\"{mode}\"}}}}\n{{\"clock\":15.5,\"live\":{{\"p\":0.5,\"players\":[{{\"account\":1,\"damage\":5}}],\"sec\":15,\"stage\":0}}}}\n{last}\n")
        };
        let (first, second) = (told((1..=3).map(|a| row(a, 60_000.0)).collect()), told(vec![row(4, 60_000.0), row(5, 60_000.0), row(6, 20_000.0)]));
        write("20261216_100000", &log("clan", &first), 3600);
        write("20261216_110000", &log("clan", &second), 3600);
        write("20261216_120000", &log("pvp", &second), 3600); // not a clan battle: no part of the medians
        write("20261216_130000", "{\"battle\":{\"mode\":\"clan\"}}\n{\"clock\":15.5,\"live\":{\"players\":[{\"account\":1,\"xp\":2500}],\"settled\":true}}\n", 3600);
        let read = |id: &str| clan(&dir, id, &read_log(&dir, id).unwrap());
        let before = read("20261216_110000").unwrap();
        // as it was kept, and with the one who fired as the ship does (six of it here) for a third of its damage
        assert_eq!((&before.rows[..2], before.offset), (&second.rows[..2], 12.5));
        assert_eq!(before.rows[2].marks.iter().map(|m| m.kind).collect::<Vec<_>>(), [Kind::Torpedoed, Kind::Fired]);
        assert_eq!(read("20261216_130000"), None, "settled by a build that did not tell it");
        for id in ["20261216_100000", "20261216_110000"] {
            pack_log(&log_file(&dir, id), &read_log(&dir, id).unwrap(), log_pack::pack).unwrap();
        }
        let after = read("20261216_110000");
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(after, Some(before));
    }

    #[test]
    fn a_finished_log_is_packed_and_reads_as_before() {
        let (dir, write) = aged_logs("pack");
        let frame = |sec: u32| format!("{{\"clock\":{sec}.5,\"live\":{{\"p\":0.{sec},\"players\":[{{\"account\":1,\"damage\":{sec}}}],\"sec\":{sec},\"stage\":0}}}}\n");
        let open = ["{\"battle\":{\"map\":\"x\"}}\n".to_string(), frame(15), frame(25)].concat();
        let settled = format!("{open}{}", "{\"clock\":21.5,\"live\":{\"players\":[{\"account\":1,\"damage\":25,\"xp\":900}],\"settled\":true}}\n");
        // settled an hour ago; settled just now; on show; an hour old and still open; open for two days; not a battle's name
        for (id, log, age) in [("20261210_100000", &settled, 3600), ("20261210_110000", &settled, 60), ("20261210_120000", &settled, 3600), ("20261210_130000", &open, 3600), ("20261210_140000", &open, 200_000), ("notes", &open, 200_000)] {
            write(id, log, age);
        }
        let read = |id: &str| (curve(&dir, id), players(&dir, id), swings(&dir, id), read_log(&dir, id), list(&dir, &[], &dir.join("none.json"), &dir));
        let before = read("20261210_100000");
        let mut settler = Settler::new(dir.clone(), dir.join("no-replays"), None);
        let mut packed = Vec::new();
        // nothing before a look that found nothing to settle, then one log a look
        assert_eq!(settler.pack("20261210_120000"), None);
        for _ in 0..4 {
            settler.looked = None;
            assert!(settler.poll().is_none());
            packed.extend(settler.pack("20261210_120000"));
        }
        assert_eq!(packed, ["20261210_140000", "20261210_100000"]);
        let mut files: Vec<String> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().into_string().unwrap()).collect();
        files.sort();
        assert_eq!(files, ["20261210_100000.pack", "20261210_110000.jsonl", "20261210_120000.jsonl", "20261210_130000.jsonl", "20261210_140000.pack", "notes.jsonl"]);
        assert_eq!(read("20261210_100000"), before);
        assert_eq!(before.3.as_deref(), Some(settled.as_bytes()));
        assert_eq!(crate::recent::log::facts(&log_file(&dir, "20261210_100000"), 1).late, Some(0.25));
        // "notes" is no battle's name: not listed (none of /history/<id>/… could open it either)
        assert_eq!(before.4.len(), 5);

        // a .jsonl beside the packed one is the log: `serve` has written the battle again
        write("20261210_100000", &open, 3600);
        assert_eq!(read_log(&dir, "20261210_100000").as_deref(), Some(open.as_bytes()));
        assert_eq!(list(&dir, &[], &dir.join("none.json"), &dir).len(), 5);
        // and a packed file that is cut off is no log, and stays where it is
        std::fs::remove_file(log_file(&dir, "20261210_100000")).unwrap();
        let whole = std::fs::read(dir.join("20261210_140000.pack")).unwrap();
        std::fs::write(dir.join("20261210_140000.pack"), &whole[..whole.len() / 2]).unwrap();
        assert_eq!((curve(&dir, "20261210_140000"), read_log(&dir, "20261210_140000")), (None, None));
        assert!(dir.join("20261210_140000.pack").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_operations_log_is_packed_once_quiet_and_not_on_show() {
        // Pre-populate stale files in the PID-keyed temp dir to ensure `aged_logs` clears leftovers (PID reuse).
        let stale = std::env::temp_dir().join(format!("potato-radar-pack-quiet-{}", std::process::id()));
        std::fs::create_dir_all(&stale).unwrap();
        std::fs::write(stale.join("20261210_110000.pack"), b"stale").unwrap();

        let (dir, write) = aged_logs("pack-quiet");
        let log = "{\"battle\":{}}\n{\"clock\":1.5,\"live\":{\"p\":0.5,\"sec\":1}}\n";
        write("20261210_100000", log, 3600);
        write("20261210_110000", log, 3600);
        write("20261210_120000", log, 60);
        assert_eq!(pack_quiet(&dir, "20261210_110000"), 1);
        let mut left: Vec<String> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().into_string().unwrap()).collect();
        left.sort();
        assert_eq!(left, ["20261210_100000.pack", "20261210_110000.jsonl", "20261210_120000.jsonl"]);
        assert_eq!(read_log(&dir, "20261210_100000").as_deref(), Some(log.as_bytes()));
        assert_eq!(pack_quiet(&dir, ""), 1, "the one on show, once it is not");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_log_is_only_removed_once_its_packed_form_reads_the_same() {
        let (dir, write) = aged_logs("pack-fails");
        let log = "{\"battle\":{}}\n{\"clock\":1.5,\"live\":{\"p\":0.5,\"sec\":1}}\n{\"clock\":2.5,\"live\":{\"p\":0.6,\"sec\":2}}\n";
        let file = log_file(&dir, "20261210_100000");
        write("20261210_100000", log, 3600);
        let left = || std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().into_string().unwrap()).collect::<Vec<_>>();
        let cut = |log: &[u8]| log_pack::pack(log).map(|p| p[..p.len() - 9].to_vec());
        let other = |_: &[u8]| log_pack::pack(b"{\"battle\":{}}\n{\"clock\":1.5,\"live\":{\"p\":0.5,\"sec\":1}}\n");
        let failed = |_: &[u8]| -> anyhow::Result<Vec<u8>> { anyhow::bail!("no") };
        // cut off, a frame short, not packed at all, and added to while it was being packed
        assert!(pack_log(&file, log.as_bytes(), cut).is_err());
        assert!(pack_log(&file, log.as_bytes(), other).is_err());
        assert!(pack_log(&file, log.as_bytes(), failed).is_err());
        assert!(pack_log(&file, &log.as_bytes()[..log.len() - 40], log_pack::pack).is_err());
        assert_eq!((left(), std::fs::read_to_string(&file).unwrap().as_str()), (vec!["20261210_100000.jsonl".to_string()], log));
        // the settler leaves it alone for a day after that, and the log still reads
        let mut settler = Settler::new(dir.clone(), dir.join("no-replays"), None);
        std::fs::create_dir(file.with_extension("pack")).unwrap(); // nothing can be renamed onto .pack
        assert!(settler.poll().is_none() && settler.pack("").is_none());
        std::fs::remove_dir(file.with_extension("pack")).unwrap();
        settler.looked = None;
        assert!(settler.poll().is_none() && settler.pack("").is_none());
        assert_eq!((left(), curve(&dir, "20261210_100000")), (vec!["20261210_100000.jsonl".to_string()], Some(vec![(1.0, 0.5), (2.0, 0.6)])));
        assert_eq!(pack_log(&file, log.as_bytes(), log_pack::pack).ok(), std::fs::metadata(file.with_extension("pack")).ok().map(|m| m.len() as usize));
        assert_eq!((left(), curve(&dir, "20261210_100000")), (vec!["20261210_100000.pack".to_string()], Some(vec![(1.0, 0.5), (2.0, 0.6)])));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn malformed_log_objects_do_not_hide_other_battles_or_frames() {
        let dir = std::env::temp_dir().join(format!("potato-log-shape-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let id = "20261210_150246";
        std::fs::write(dir.join("20261210_160000.jsonl"), "[]\n").unwrap();
        std::fs::write(dir.join(format!("{id}.jsonl")), "{\"battle\":{}}\n{\"live\":{\"players\":[{}]}}\n0\n{\"live\":[]}\n").unwrap();
        assert_eq!(list(&dir, &[], &dir.join("results.json"), &dir).len(), 1);
        assert_eq!(players(&dir, id), Some(json!([{}])));
        assert!(swings(&dir, id).is_some());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn newest_first_with_cached_results_and_bad_logs_skipped() {
        let dir = std::env::temp_dir().join(format!("potato-radar-history-{}", std::process::id()));
        let logs = dir.join("live-log");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(logs.join("20261210_144042.jsonl"), "{\"battle\":{\"map\":\"14_Atlantic\"}}\n{\"clock\":1}\n").unwrap();
        std::fs::write(logs.join("20261210_150246.jsonl"), "{\"battle\":{\"map\":\"38_Canada\"}}\n").unwrap();
        std::fs::write(logs.join("20261210_160000.jsonl"), "not json\n").unwrap();
        // A valid display prefix alone must never admit a new battle to the cache.
        let broken = log_pack::pack(br#"{"battle":{"map":"x"},"seats":{},"research":{"observations":"cut"#).unwrap();
        std::fs::write(logs.join("20261210_170000.pack"), broken).unwrap();
        // the Atlantic replay is long gone (the game keeps 30): its result has to come from the cache
        let cache = dir.join("history-results.json");
        std::fs::write(&cache, r#"{"20261210_144042":{"result":"win","duration":970}}"#).unwrap();

        let got = list(&logs, &[dir.join("no-replays-here")], &cache, &dir);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(
            got,
            vec![
                json!({ "id": "20261210_150246", "battle": { "map": "38_Canada" }, "result": null, "duration": null, "account": null, "region": null }),
                json!({ "id": "20261210_144042", "battle": { "map": "14_Atlantic" }, "result": "win", "duration": 970, "account": null, "region": null }),
            ]
        );
    }

    #[test]
    fn list_reports_account_and_region_from_battle_or_replay() {
        let dir = std::env::temp_dir().join(format!("potato-radar-history-acct-{}", std::process::id()));
        let (logs, replays) = (dir.join("live-log"), dir.join("replays"));
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::create_dir_all(&replays).unwrap();
        std::fs::write(logs.join("20261214_200354.jsonl"), r#"{"battle":{"map":"58_RidgeNew"}}"#.to_string() + "\n").unwrap();
        std::fs::write(
            logs.join("20261216_121744.jsonl"),
            r#"{"battle":{"region":"ASIA","allies":{"players":[{"is_self":true,"account_id":"2031646775","name":"gabale"}]}}}"#.to_string() + "\n",
        )
        .unwrap();
        let mut rep = vec![0x12, 0x32, 0x34, 0x11];
        rep.extend_from_slice(&3u32.to_le_bytes());
        for blk in [&b"{}"[..], b"{}", b"676290577.267291"] {
            rep.extend_from_slice(&(blk.len() as u32).to_le_bytes());
            rep.extend_from_slice(blk);
        }
        std::fs::write(replays.join("20261214_200354_x.wowsreplay"), rep).unwrap();
        let got = list(&logs, &[replays], &dir.join("results.json"), &dir);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!((&got[0]["account"], &got[0]["region"]), (&json!(2_031_646_775), &json!("ASIA")));
        assert_eq!((&got[1]["account"], &got[1]["region"]), (&json!(676_290_577), &json!("EU")));
    }

    #[test]
    fn list_keeps_random_battles_short_of_twelve() {
        let dir = std::env::temp_dir().join(format!("potato-radar-history-short-pvp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let logs = dir.join("live-log");
        std::fs::create_dir_all(&logs).unwrap();
        let side = |n: usize, offset: usize| -> Vec<Value> {
            (0..n)
                .map(|i| json!({"is_self": offset == 0 && i == 0, "account_id": format!("{}", 2031646775 + offset + i), "name": format!("P{}", offset + i), "status": "ready"}))
                .collect()
        };
        let off_peak = json!({"battle":{"mode":"pvp","allies":{"players":side(9, 0)},"enemies":{"players":side(10, 100)}}}).to_string();
        std::fs::write(logs.join("20261218_031500.jsonl"), format!("{off_peak}\n")).unwrap();
        let got = list(&logs, &[], &dir.join("results.json"), &dir);
        std::fs::remove_dir_all(&dir).unwrap();
        let ids: Vec<_> = got.iter().map(|v| v["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["20261218_031500"]);
    }

    #[test]
    fn list_filters_out_bot_filled_random_battles() {
        let dir = std::env::temp_dir().join(format!("potato-radar-history-bots-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let logs = dir.join("live-log");
        std::fs::create_dir_all(&logs).unwrap();
        let six: Vec<Value> = (0..6).map(|i| json!({"is_self": i == 0, "account_id": format!("{}", 2031646775 + i), "name": format!("P{i}"), "status": "ready"})).collect();
        let human = json!({"battle":{"mode":"pvp","allies":{"players":six},"enemies":{"players":six}}}).to_string();
        let room_1v0 = json!({"battle":{"mode":"pvp","allies":{"players":[six[0].clone()]},"enemies":{"players":[]}}}).to_string();
        let ranked = json!({"battle":{"mode":"ranked","allies":{"players":six},"enemies":{"players":six}}}).to_string();
        let clan = json!({"battle":{"mode":"clan","allies":{"players":six},"enemies":{"players":six}}}).to_string();
        let bot_pvp = r#"{"battle":{"mode":"pvp","allies":{"players":[{"is_self":true,"account_id":"2031646775","name":"gabale","status":"ready"}]},"enemies":{"players":[{"name":":Bot_01:","status":"bot"}]}}}"#;
        let coop = r#"{"battle":{"mode":"cooperative","enemies":{"players":[{"name":":Bot_01:","status":"bot"}]}}}"#;
        std::fs::write(logs.join("20261216_100000.jsonl"), format!("{human}\n")).unwrap();
        std::fs::write(logs.join("20261216_103000.jsonl"), format!("{room_1v0}\n")).unwrap();
        std::fs::write(logs.join("20261216_110000.jsonl"), format!("{bot_pvp}\n")).unwrap();
        std::fs::write(logs.join("20261216_120000.jsonl"), format!("{coop}\n")).unwrap();
        std::fs::write(logs.join("20261216_130000.jsonl"), format!("{ranked}\n")).unwrap();
        std::fs::write(logs.join("20261216_140000.jsonl"), format!("{clan}\n")).unwrap();
        let got = list(&logs, &[], &dir.join("results.json"), &dir);
        std::fs::remove_dir_all(&dir).unwrap();
        let ids: Vec<_> = got.iter().map(|v| v["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["20261216_140000", "20261216_130000", "20261216_100000"]);
    }

    #[test]
    fn recheck_modes_cleans_unrecorded_logs_stats_and_seen_and_keeps_undecidable() {
        let dir = std::env::temp_dir().join(format!("potato-radar-recheck-2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (logs, replays) = (dir.join("live-log"), dir.join("replays"));
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::create_dir_all(&replays).unwrap();
        // Simulate an install that already ran v0.1.13's pass.
        std::fs::write(dir.join("modes-checked"), "").unwrap();

        let mk_log = |mode: &str, allies_n: usize, enemies_n: usize| {
            let side = |n: usize, is_ally: bool| -> Vec<Value> {
                (0..n)
                    .map(|i| {
                        json!({
                            "is_self": is_ally && i == 0,
                            "account_id": format!("{}", if is_ally { 2000000001 + i } else { 2000000101 + i }),
                            "name": format!("Player_{}_{i}", if is_ally { "A" } else { "E" }),
                            "status": "ready"
                        })
                    })
                    .collect()
            };
            format!(
                "{}\n",
                json!({
                    "battle": {
                        "mode": mode,
                        "region": "ASIA",
                        "map": "00_CO_ocean",
                        "date_time": "14.12.2026 10:00:00",
                        "allies": { "players": side(allies_n, true) },
                        "enemies": { "players": side(enemies_n, false) }
                    }
                })
            )
        };

        // 1. 6-a-side pvp without replay -> undecidable (could be off-peak random), stays
        std::fs::write(logs.join("20261214_100000.jsonl"), mk_log("pvp", 6, 6)).unwrap();
        std::fs::write(logs.join("20261214_103000.jsonl"), mk_log("pvp", 1, 0)).unwrap();
        // 3. cooperative, no replay -> removable by log
        std::fs::write(logs.join("20261214_110000.jsonl"), mk_log("cooperative", 9, 9)).unwrap();
        std::fs::write(logs.join("20261215_211927.jsonl"), mk_log("pvp", 12, 12)).unwrap();
        std::fs::write(replays.join("20261215_211927_PASB740-New-Jersey_00_CO_ocean.korablireplay"), replay::training_room(true)).unwrap();
        // 5. 12-a-side pvp, no replay -> undecidable, stays
        std::fs::write(logs.join("20261214_120000.jsonl"), mk_log("pvp", 12, 12)).unwrap();
        // 6. ranked (7v7), no replay -> stays
        std::fs::write(logs.join("20261214_130000.jsonl"), mk_log("ranked", 7, 7)).unwrap();
        // 7. clan (7v7), no replay -> stays in history (not in recent.jsonl)
        std::fs::write(logs.join("20261214_140000.jsonl"), mk_log("clan", 7, 7)).unwrap();

        // Matching seen.jsonl entries with seats for the 5 non-ranked/non-clan battles
        let seen_lines: String = ["20261214_100000", "20261214_103000", "20261214_110000", "20261215_211927", "20261214_120000"]
            .into_iter()
            .map(|id| format!("{{\"id\":\"{id}\",\"win\":true,\"p\":[[2000000001,3529455312,1,900,50000,1,600]]}}\n"))
            .collect();
        let seen_path = dir.join(crate::seen::FILE);
        std::fs::write(&seen_path, seen_lines).unwrap();
        let seen = std::sync::Arc::new(crate::seen::Table::open(seen_path.clone()));

        // Matching recent.jsonl rows (the 5 above + ranked)
        let fixture: Value = serde_json::from_str(include_str!("../tests/fixtures/recent_rows.json")).unwrap();
        let base_row = &fixture["rows"][0];
        let recent_lines: String = [
            ("20261214_100000", "pvp", 6),
            ("20261214_103000", "pvp", 1),
            ("20261214_110000", "cooperative", 9),
            ("20261215_211927", "pvp", 12),
            ("20261214_120000", "pvp", 12),
            ("20261214_130000", "ranked", 7),
        ]
        .into_iter()
        .map(|(id, mode, team_n)| {
            let mut r = base_row.clone();
            (r["id"], r["mode"], r["team_n"]) = (json!(id), json!(mode), json!(team_n));
            format!("{r}\n")
        })
        .collect();
        let recent_path = dir.join("recent.jsonl");
        std::fs::write(&recent_path, &recent_lines).unwrap();

        // Read-time guard in list() must already hide 1v0 pvp and cooperative while keeping 6v6 pvp
        let before_list: Vec<String> = list(&logs, std::slice::from_ref(&replays), &dir.join("results.json"), &dir)
            .into_iter()
            .map(|v| v["id"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(before_list, ["20261215_211927", "20261214_140000", "20261214_130000", "20261214_120000", "20261214_100000"]);

        let report = recheck_modes(&logs, std::slice::from_ref(&replays), &seen);
        mark_modes_checked(&logs, &report);
        assert_eq!(report.removed, ["20261214_103000", "20261214_110000", "20261215_211927"]);
        assert_eq!(report.undecidable, ["20261214_100000", "20261214_120000"]);

        assert!(dir.join("modes-checked-2").exists());
        let removed_dir = dir.join("live-log-removed");
        for id in ["20261214_103000", "20261214_110000", "20261215_211927"] {
            assert!(!logs.join(format!("{id}.jsonl")).exists(), "{id} should leave live-log");
            assert!(removed_dir.join(format!("{id}.jsonl")).exists(), "{id} should be backed up in live-log-removed");
            assert!(seen.not_random(id), "{id} should be marked not_random in seen");
        }
        for id in ["20261214_100000", "20261214_120000", "20261214_130000", "20261214_140000"] {
            assert!(logs.join(format!("{id}.jsonl")).exists(), "{id} should stay in live-log");
        }
        assert!(!seen.not_random("20261214_100000"));
        assert!(!seen.not_random("20261214_120000"));
        let seen_rows: HashMap<String, usize> = crate::seen::read(&seen_path).into_iter().map(|b| (b.id, b.players.len())).collect();
        assert_eq!(seen_rows["20261214_103000"], 0);
        assert_eq!(seen_rows["20261214_110000"], 0);
        assert_eq!(seen_rows["20261215_211927"], 0);
        assert_eq!(seen_rows["20261214_100000"], 1);
        assert_eq!(seen_rows["20261214_120000"], 1);

        let mut store = crate::recent::store::Store::open(recent_path.clone()).with_seen(seen.clone());
        store.sync(std::slice::from_ref(&replays), &logs).unwrap();
        let backup = dir.join("recent.jsonl.before-modes");
        assert!(backup.exists(), "recent.jsonl.before-modes should be created");
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), recent_lines);
        let kept_stats: Vec<&str> = store.rows().iter().map(|r| r.id.as_str()).collect();
        assert_eq!(kept_stats, ["20261214_100000", "20261214_120000", "20261214_130000"]);

        let after_list: Vec<String> = list(&logs, std::slice::from_ref(&replays), &dir.join("results.json"), &dir)
            .into_iter()
            .map(|v| v["id"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(after_list, ["20261214_140000", "20261214_130000", "20261214_120000", "20261214_100000"]);

        // Second call is a no-op
        let second = recheck_modes(&logs, std::slice::from_ref(&replays), &seen);
        assert_eq!(second, RecheckReport::default());
        assert_eq!(crate::seen::read(&seen_path).len(), 5);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn battle_has_bots_is_false_for_human_ids_sniper() {
        let battle = json!({
            "mode": "pvp",
            "allies": {"players": [{"is_self": true, "account_id": "2031646775", "name": "IDS_SNIPER", "status": "ready"}]},
            "enemies": {"players": [{"account_id": "2031646776", "name": "EnemyHuman", "status": "ready"}]}
        });
        assert!(!battle_has_bots(&battle));
        assert!(battle_has_bots(&json!({"enemies": {"players": [{"name": ":Bot_01:", "status": "ready"}]}})));
        assert!(battle_has_bots(&json!({"enemies": {"players": [{"name": "Any", "status": "bot"}]}})));
        assert!(battle_has_bots(&json!({"enemies": {"players": [{"name": "Any", "account_id": "0"}]}})));
    }

    #[test]
    fn recent_battles_excludes_non_pvp_and_bots() {
        let dir = std::env::temp_dir().join(format!("potato-radar-recent-battles-{}", std::process::id()));
        let logs = dir.join("live-log");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&logs).unwrap();
        let write = |id: &str, mode: Option<&str>, bot: bool| {
            let mut b = json!({
                "allies": { "players": [{ "account_id": "7", "ship": { "id": "3751753680" }, "status": "ready" }] },
                "enemies": { "players": [if bot { json!({ "account_id": "-1", "name": ":Bot:", "status": "bot", "ship": { "id": "3751753680" } }) } else { json!({ "account_id": "8", "ship": { "id": "3751753680" }, "status": "ready" }) }] },
            });
            if let Some(m) = mode {
                b["mode"] = json!(m);
            }
            std::fs::write(logs.join(format!("{id}.jsonl")), format!("{}\n", json!({ "battle": b }))).unwrap();
        };
        write("20261218_100000", Some("clan"), false);
        write("20261218_100500", Some("ranked"), false);
        write("20261218_101000", Some("pvp"), true);
        write("20261218_101500", Some("pvp"), false);
        write("20261218_102000", None, false);
        let results = dir.join("history-results.json");
        std::fs::write(
            &results,
            r#"{"20261218_100000":{"result":"win","duration":600},"20261218_100500":{"result":"win","duration":600},"20261218_101000":{"result":"win","duration":600},"20261218_101500":{"result":"win","duration":600},"20261218_102000":{"result":"loss","duration":600}}"#,
        )
        .unwrap();
        let before = parse_battle_time("20261218_104000").unwrap();
        let got: Vec<String> = recent_battles(&logs, &results, before, 5_400).into_iter().map(|b| b.id).collect();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(got, ["20261218_102000", "20261218_101500"]);
    }

    #[test]
    fn audit_h01_1_recheck_marker_waits_for_completion_and_failed_move() {
        // Case 1: recheck_modes alone must not write modes-checked-2; only mark_modes_checked stops future runs.
        let dir = std::env::temp_dir().join(format!("potato-radar-audit-h01-1-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let logs = dir.join("live-log");
        std::fs::create_dir_all(&logs).unwrap();
        let seen = std::sync::Arc::new(crate::seen::Table::open(dir.join(crate::seen::FILE)));
        let log_1v0 = r#"{"battle":{"mode":"pvp","allies":{"players":[{"is_self":true,"account_id":"1","name":"P1","status":"ready"}]},"enemies":{"players":[]}}}"#;
        std::fs::write(logs.join("20261214_103000.jsonl"), format!("{log_1v0}\n")).unwrap();

        let first = recheck_modes(&logs, &[], &seen);
        assert_eq!(first.removed, ["20261214_103000"]);
        assert!(!first.move_failed);
        assert!(!dir.join(MODES_CHECKED).exists(), "recheck_modes must not write modes-checked-2 before caller finishes");

        std::fs::write(logs.join("20261214_104000.jsonl"), format!("{log_1v0}\n")).unwrap();
        let second = recheck_modes(&logs, &[], &seen);
        assert_eq!(second.removed, ["20261214_104000"]);

        mark_modes_checked(&logs, &second);
        assert!(dir.join(MODES_CHECKED).exists());

        std::fs::write(logs.join("20261214_105000.jsonl"), format!("{log_1v0}\n")).unwrap();
        let third = recheck_modes(&logs, &[], &seen);
        assert!(third.removed.is_empty());
        assert!(logs.join("20261214_105000.jsonl").exists());
        let _ = std::fs::remove_dir_all(&dir);

        // Case 2: a failed backup move must set move_failed and prevent mark_modes_checked from writing the marker.
        let dir2 = std::env::temp_dir().join(format!("potato-radar-audit-h01-1-fail-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir2);
        let logs2 = dir2.join("live-log");
        std::fs::create_dir_all(&logs2).unwrap();
        // Blocking file at REMOVED_LOGS forces create_dir_all(removed_dir) inside move_to_backup to fail.
        std::fs::write(dir2.join(REMOVED_LOGS), "blocker").unwrap();
        std::fs::write(logs2.join("20261214_110000.jsonl"), "{\"battle\":{\"mode\":\"cooperative\"}}\n").unwrap();
        let seen2 = std::sync::Arc::new(crate::seen::Table::open(dir2.join(crate::seen::FILE)));
        let r = recheck_modes(&logs2, &[], &seen2);
        mark_modes_checked(&logs2, &r);
        let failed = r.move_failed;
        let marker_exists = dir2.join(MODES_CHECKED).exists();
        let _ = std::fs::remove_dir_all(&dir2);
        assert!(failed, "failed move_to_backup must set RecheckReport::move_failed");
        assert!(!marker_exists, "modes-checked-2 must not be written when any move failed");
    }

    #[test]
    fn audit_h01_4_gated_settler_waits_before_touching_logs() {
        let dir = std::env::temp_dir().join(format!("potato-radar-audit-h01-4-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (logs, replays) = (dir.join("live-log"), dir.join("replays"));
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::create_dir_all(&replays).unwrap();
        let id = "20261215_211927";
        let log_path = log_file(&logs, id);
        std::fs::write(&log_path, "{\"battle\":{\"mode\":\"pvp\"}}\n{\"clock\":10.0,\"live\":{\"players\":[{\"account\":7,\"damage\":1000}]}}\n").unwrap();
        std::fs::write(replays.join(format!("{id}_room.korablireplay")), replay::training_room(true)).unwrap();

        let gate = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut settler = Settler::new(logs, replays, None).with_gate(gate.clone());
        assert!(settler.poll().is_none());
        assert!(settler.pack("").is_none());
        assert!(log_path.exists(), "gated Settler must not touch unsettled non-recorded log while gate is closed");

        gate.store(true, std::sync::atomic::Ordering::Release);
        settler.poll();
        let exists_after = log_path.exists();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(!exists_after, "Settler must handle the log once gate opens");
    }

    #[test]
    fn audit_h01_5_unfinished_replay_does_not_hide_log_from_recheck() {
        let dir = std::env::temp_dir().join(format!("potato-radar-audit-h01-5-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (logs, replays) = (dir.join("live-log"), dir.join("replays"));
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::create_dir_all(&replays).unwrap();
        let seen = std::sync::Arc::new(crate::seen::Table::open(dir.join(crate::seen::FILE)));

        let id_1v0 = "20261214_103000";
        let log_1v0 = r#"{"battle":{"mode":"pvp","allies":{"players":[{"is_self":true,"account_id":"1","name":"P1","status":"ready"}]},"enemies":{"players":[]}}}"#;
        std::fs::write(logs.join(format!("{id_1v0}.jsonl")), format!("{log_1v0}\n")).unwrap();
        std::fs::write(replays.join(format!("{id_1v0}_room.korablireplay")), replay::training_room(false)).unwrap();

        // Unfinished replay paired with a 12v12-looking pvp log (non-empty both sides, no bots) -> must be reported undecidable.
        let id_pvp = "20261214_120000";
        let log_pvp = r#"{"battle":{"mode":"pvp","allies":{"players":[{"is_self":true,"account_id":"1","name":"P1","status":"ready"}]},"enemies":{"players":[{"account_id":"2","name":"P2","status":"ready"}]}}}"#;
        std::fs::write(logs.join(format!("{id_pvp}.jsonl")), format!("{log_pvp}\n")).unwrap();
        std::fs::write(replays.join(format!("{id_pvp}_pvp.korablireplay")), replay::training_room(false)).unwrap();

        let report = recheck_modes(&logs, std::slice::from_ref(&replays), &seen);
        let removed_exists = dir.join(REMOVED_LOGS).join(format!("{id_1v0}.jsonl")).exists();
        let log_1v0_left = logs.join(format!("{id_1v0}.jsonl")).exists();
        let log_pvp_left = logs.join(format!("{id_pvp}.jsonl")).exists();
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(report.removed, [id_1v0]);
        assert_eq!(report.undecidable, [id_pvp]);
        assert!(removed_exists && !log_1v0_left);
        assert!(log_pvp_left);
        assert!(seen.not_random(id_1v0));
    }

    #[test]
    fn audit_h01_7_recent_battles_excludes_unrecorded_empty_side_pvp() {
        let dir = std::env::temp_dir().join(format!("potato-radar-audit-h01-7-{}", std::process::id()));
        let logs = dir.join("live-log");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&logs).unwrap();
        let empty_side_pvp = json!({
            "battle": {
                "mode": "pvp",
                "allies": { "players": [{ "account_id": "7", "ship": { "id": "3751753680" }, "status": "ready" }] },
                "enemies": { "players": [] }
            }
        });
        let valid_pvp = json!({
            "battle": {
                "mode": "pvp",
                "allies": { "players": [{ "account_id": "7", "ship": { "id": "3751753680" }, "status": "ready" }] },
                "enemies": { "players": [{ "account_id": "8", "ship": { "id": "3751753680" }, "status": "ready" }] }
            }
        });
        std::fs::write(logs.join("20261218_101000.jsonl"), format!("{empty_side_pvp}\n")).unwrap();
        std::fs::write(logs.join("20261218_101500.jsonl"), format!("{valid_pvp}\n")).unwrap();
        let results = dir.join("history-results.json");
        std::fs::write(&results, r#"{"20261218_101000":{"result":"win","duration":600},"20261218_101500":{"result":"win","duration":600}}"#).unwrap();
        let before = parse_battle_time("20261218_104000").unwrap();
        let got: Vec<String> = recent_battles(&logs, &results, before, 5_400).into_iter().map(|b| b.id).collect();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(got, ["20261218_101500"]);
    }

    #[test]
    fn unrecorded_label_names_bot_padded_random() {
        let bot_pvp = json!({
            "matchGroup": "pvp",
            "playersPerTeam": 12,
            "vehicles": [
                { "id": 1, "name": "Player_01", "relation": 0, "shipId": 1 },
                { "id": 2, "name": ":Bot_01:", "relation": 2, "shipId": 1 }
            ]
        });
        let training = json!({ "matchGroup": "training", "playersPerTeam": 12, "vehicles": [] });
        assert_eq!(unrecorded_label(&bot_pvp), "补了机器人的随机战");
        assert_eq!(unrecorded_label(&training), "training");
    }

    #[test]
    fn parse_battle_time_rejects_malformed_and_overflow_inputs() {
        for bad in [
            "01.01.999999999999999 00:00:00",
            "01.01.2026 -9999999999999999:00:00",
            "01.01.-9223372036854775808 00:00:00",
            "01.01.2026 +00:00:00",
            "01.01.1969 00:00:00",
            "01.01.10000 00:00:00",
            "19691231_235959",
            "01.01.2026 00:-1:00",
            "01.01.2026 00:00:-1",
        ] {
            assert_eq!(parse_battle_time(bad), None, "expected None for {bad}");
        }
        let t = parse_battle_time("20261218_104000").unwrap();
        assert_eq!(parse_battle_time("18.12.2026 10:40:00"), Some(t));
    }

    #[test]
    fn recent_battles_clamps_extreme_duration_without_overflow() {
        let dir = std::env::temp_dir().join(format!("potato-radar-recent-overflow-{}", std::process::id()));
        let logs = dir.join("live-log");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&logs).unwrap();
        let valid_pvp = json!({
            "battle": {
                "mode": "pvp",
                "allies": { "players": [{ "account_id": "7", "ship": { "id": "3751753680" }, "status": "ready" }] },
                "enemies": { "players": [{ "account_id": "8", "ship": { "id": "3751753680" }, "status": "ready" }] }
            }
        });
        std::fs::write(logs.join("20261218_101500.jsonl"), format!("{valid_pvp}\n")).unwrap();
        std::fs::write(logs.join("20261218_101000.jsonl"), format!("{valid_pvp}\n")).unwrap();
        let results = dir.join("history-results.json");
        std::fs::write(
            &results,
            format!(
                r#"{{"20261218_101500":{{"result":"win","duration":{}}},"20261218_101000":{{"result":"win","duration":{}}}}}"#,
                i64::MAX,
                i64::MIN
            ),
        )
        .unwrap();
        let before = parse_battle_time("20261218_104000").unwrap();
        let got: Vec<String> = recent_battles(&logs, &results, before, 5_400).into_iter().map(|b| b.id).collect();
        let min_got = recent_battles(&logs, &results, i64::MIN, 5_400);
        let _ = std::fs::remove_dir_all(&dir);
        // i64::MAX clamped to 86_400 -> ends after before -> skipped; negative defaults to 900 -> included
        assert_eq!(got, ["20261218_101000"]);
        assert!(min_got.is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn settler_and_recheck_refuse_junction_at_logs_or_removed_dir() {
        // Case 1: junction at data/live-log -> outside must not be touched by Settler::poll or recheck_modes
        let dir1 = std::env::temp_dir().join(format!("potato-radar-history-junc1-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir1);
        let outside = dir1.join("outside");
        let data = dir1.join("data");
        let replays = dir1.join("replays");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&replays).unwrap();
        let id = "20261218_010000";
        let log = "{\"battle\":{\"mode\":\"pvp\"}}\n{\"clock\":600.5,\"live\":{\"stage\":0,\"sec\":570,\"p\":0.4,\"players\":[{\"account\":1,\"damage\":1000}]}}\n";
        std::fs::write(outside.join(format!("{id}.jsonl")), log).unwrap();
        std::fs::write(replays.join(format!("{id}_room.korablireplay")), replay::training_room(true)).unwrap();
        let logs_link = data.join("live-log");
        crate::own::junction(&logs_link, &outside).unwrap();

        let mut settler = Settler::new(logs_link.clone(), replays.clone(), None);
        assert!(settler.poll().is_none());
        assert!(outside.join(format!("{id}.jsonl")).is_file());

        let seen = crate::seen::Table::open(data.join(crate::seen::FILE));
        let report1 = recheck_modes(&logs_link, std::slice::from_ref(&replays), &seen);
        assert!(report1.move_failed);
        assert!(outside.join(format!("{id}.jsonl")).is_file());
        assert!(!data.join(REMOVED_LOGS).exists());
        let _ = std::fs::remove_dir_all(&dir1);

        // Case 2: junction at data/live-log-removed -> recheck_modes must not move files into outside2
        let dir2 = std::env::temp_dir().join(format!("potato-radar-history-junc2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir2);
        let outside2 = dir2.join("outside2");
        let data2 = dir2.join("data");
        let logs2 = data2.join("live-log");
        let replays2 = dir2.join("replays");
        std::fs::create_dir_all(&outside2).unwrap();
        std::fs::create_dir_all(&logs2).unwrap();
        std::fs::create_dir_all(&replays2).unwrap();
        std::fs::write(logs2.join(format!("{id}.jsonl")), log).unwrap();
        std::fs::write(replays2.join(format!("{id}_room.korablireplay")), replay::training_room(true)).unwrap();
        crate::own::junction(&data2.join(REMOVED_LOGS), &outside2).unwrap();

        let seen2 = crate::seen::Table::open(data2.join(crate::seen::FILE));
        let report2 = recheck_modes(&logs2, std::slice::from_ref(&replays2), &seen2);
        assert!(report2.move_failed);
        assert!(logs2.join(format!("{id}.jsonl")).is_file());
        assert!(!outside2.join(format!("{id}.jsonl")).exists());
        let _ = std::fs::remove_dir_all(&dir2);
    }

    /// A dangling junction under the marker's name counts as the marker, as it does for serve (Gemini's second review):
    /// the logs are not looked through and moved again at every start.
    #[cfg(windows)]
    #[test]
    fn a_dangling_link_at_the_marker_counts_as_checked() {
        let dir = std::env::temp_dir().join(format!("potato-radar-history-dangling-marker-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (logs, replays, gone) = (dir.join("live-log"), dir.join("replays"), dir.join("gone"));
        let id = "20261218_010000";
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::create_dir_all(&replays).unwrap();
        std::fs::create_dir_all(&gone).unwrap();
        std::fs::write(logs.join(format!("{id}.jsonl")), "{\"battle\":{\"mode\":\"pvp\"}}\n").unwrap();
        std::fs::write(replays.join(format!("{id}_room.korablireplay")), replay::training_room(true)).unwrap();
        crate::own::junction(&dir.join(MODES_CHECKED), &gone).unwrap();
        std::fs::remove_dir(&gone).unwrap();

        let seen = crate::seen::Table::open(dir.join(crate::seen::FILE));
        let report = recheck_modes(&logs, std::slice::from_ref(&replays), &seen);
        let kept = logs.join(format!("{id}.jsonl")).is_file();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(report.removed.is_empty() && kept);
    }

    #[test]
    fn settler_and_recheck_do_not_delete_or_move_directory_named_like_log() {
        let dir = std::env::temp_dir().join(format!("potato-radar-history-dirlog-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (logs, replays) = (dir.join("live-log"), dir.join("replays"));
        let id = "20261218_010000";
        let fake_log_dir = logs.join(format!("{id}.jsonl"));
        std::fs::create_dir_all(&fake_log_dir).unwrap();
        std::fs::create_dir_all(&replays).unwrap();
        std::fs::write(fake_log_dir.join("keep.txt"), "keep").unwrap();
        std::fs::write(replays.join(format!("{id}_room.korablireplay")), replay::training_room(true)).unwrap();

        let mut settler = Settler::new(logs.clone(), replays.clone(), None);
        assert!(settler.poll().is_none());
        assert!(fake_log_dir.join("keep.txt").is_file());

        let seen = crate::seen::Table::open(dir.join(crate::seen::FILE));
        let report = recheck_modes(&logs, std::slice::from_ref(&replays), &seen);
        assert!(report.removed.is_empty());
        assert!(fake_log_dir.join("keep.txt").is_file());
        assert!(!dir.join(REMOVED_LOGS).exists());

        assert!(move_to_backup(&fake_log_dir, &dir.join(REMOVED_LOGS)).is_err());
        assert!(fake_log_dir.join("keep.txt").is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pack_log_does_not_overwrite_or_delete_hard_link_at_pack_tmp() {
        let dir = std::env::temp_dir().join(format!("potato-radar-pack-tmp-hl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (outside, logs) = (dir.join("outside"), dir.join("logs"));
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::create_dir_all(&logs).unwrap();
        let victim = outside.join("victim.txt");
        std::fs::write(&victim, b"untouched").unwrap();
        let id = "20261210_100000";
        let log = "{\"battle\":{}}\n{\"clock\":1.5,\"live\":{\"p\":0.5,\"sec\":1}}\n";
        let file = log_file(&logs, id);
        std::fs::write(&file, log).unwrap();
        let pack_tmp = logs.join(format!("{id}.pack.tmp"));
        std::fs::hard_link(&victim, &pack_tmp).unwrap();

        let pack_dir = logs.join(format!("{id}.pack"));
        std::fs::create_dir(&pack_dir).unwrap();
        assert!(pack_log(&file, log.as_bytes(), log_pack::pack).is_err());
        assert_eq!(std::fs::read(&victim).unwrap(), b"untouched");
        assert_eq!(std::fs::read(&pack_tmp).unwrap(), b"untouched");
        std::fs::remove_dir(&pack_dir).unwrap();

        pack_log(&file, log.as_bytes(), log_pack::pack).unwrap();
        assert_eq!(std::fs::read(&victim).unwrap(), b"untouched");
        assert_eq!(std::fs::read(&pack_tmp).unwrap(), b"untouched");
        assert!(logs.join(format!("{id}.pack")).is_file());
        assert_eq!(read_log(&logs, id).as_deref(), Some(log.as_bytes()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn move_to_backup_copy_fallback_does_not_write_through_hard_link() {
        use std::os::windows::fs::OpenOptionsExt;

        let dir = std::env::temp_dir().join(format!("potato-radar-backup-hl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (outside, logs, removed) = (dir.join("outside"), dir.join("logs"), dir.join("removed"));
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::create_dir_all(&removed).unwrap();
        let victim = outside.join("victim.txt");
        std::fs::write(&victim, b"untouched").unwrap();
        let src = logs.join("20261218_010000.jsonl");
        std::fs::write(&src, b"new log").unwrap();
        let dst = removed.join("20261218_010000.jsonl");
        std::fs::hard_link(&victim, &dst).unwrap();

        // FILE_SHARE_READ only (no FILE_SHARE_DELETE): rename fails and triggers copy fallback while File::open succeeds.
        let hold = std::fs::OpenOptions::new().read(true).share_mode(1).open(&src).unwrap();
        let _ = move_to_backup(&src, &removed);
        drop(hold);

        assert_eq!(std::fs::read(&victim).unwrap(), b"untouched");
        assert_eq!(std::fs::read(&dst).unwrap(), b"new log");
        assert_eq!(std::fs::read_dir(&removed).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn pack_and_pack_quiet_refuse_junction_at_logs_dir() {
        let dir = std::env::temp_dir().join(format!("potato-radar-pack-junc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (outside, data) = (dir.join("outside"), dir.join("data"));
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        let id = "20261210_100000";
        let settled = "{\"battle\":{\"map\":\"x\"}}\n{\"clock\":15.5,\"live\":{\"p\":0.5,\"players\":[{\"account\":1,\"damage\":15}],\"sec\":15,\"stage\":0}}\n{\"clock\":21.5,\"live\":{\"players\":[{\"account\":1,\"damage\":25,\"xp\":900}],\"settled\":true}}\n";
        let outside_file = outside.join(format!("{id}.jsonl"));
        std::fs::write(&outside_file, settled).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&outside_file)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(3600))
            .unwrap();

        let logs_link = data.join("live-log");
        crate::own::junction(&logs_link, &outside).unwrap();

        let mut settler = Settler::new(logs_link.clone(), dir.join("no-replays"), None);
        settler.idle = true;
        assert!(settler.pack("").is_none());
        assert!(outside_file.is_file());
        assert!(!outside.join(format!("{id}.pack")).exists());

        assert_eq!(pack_quiet(&logs_link, ""), 0);
        assert!(outside_file.is_file());
        assert!(!outside.join(format!("{id}.pack")).exists());

        assert_eq!(pack_quiet(&outside, ""), 1);
        assert!(outside.join(format!("{id}.pack")).is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn audit_b18_25_settle_clears_blame_with_the_credit() {
        let blame = Blame::load().expect("live model available");
        assert!(!blame.cleared(50_000.0, 10_000.0));
        assert!(blame.cleared(50_000.0, 60_000.0));

        let log = concat!(
            r#"{"battle":{}}"#, "\n",
            r#"{"clock":600.5,"live":{"stage":0,"sec":570,"p":0.4,"players":[{"account":1,"team":0,"damage":10000,"exact":false,"credit":50000,"blame":[400.0,50000.0]},{"account":2,"team":0,"damage":10000,"exact":false,"credit":50000,"blame":[400.0,50000.0]},{"account":3,"team":1,"damage":10000,"credit":50000,"blame":[400.0,50000.0]},{"account":4,"team":0,"damage":10000,"exact":true,"credit":50000,"blame":[400.0,50000.0]},{"account":5,"team":0,"damage":5000,"exact":false,"credit":5000,"blame":[400.0,50000.0]}]}}"#,
            "\n"
        );
        let arena = json!({ "clientVersionFromXml": "26,12,0,8873943", "clientVersionFromExe": "26,12,0,8873943" });
        let mut rows = serde_json::Map::new();
        for (account, team) in [(1i64, 0i64), (2, 0), (3, 1), (4, 0), (5, 0)] {
            let mut r = vec![json!(0); 124];
            (r[0], r[6], r[20], r[29]) = (json!(account), json!(team), json!(600.0), json!(true));
            rows.insert(account.to_string(), Value::from(r));
        }
        let mut full = vec![json!(0); 602];
        full[127] = json!(10000);
        let results = json!({
            "accountDBID": 1,
            "commonList": [0, 0, 0, -1],
            "playersPublicInfo": rows,
            "fullDataList": full
        });
        let settled: Value = serde_json::from_str(&settle(unsettled(log.as_bytes()).unwrap(), &Value::Null, &arena, &results, Some(&blame)).unwrap()).unwrap();
        let ps = settled["live"]["players"].as_array().unwrap();
        assert_eq!((&ps[0]["damage"], &ps[0]["exact"], &ps[0]["credit"], &ps[0]["blame"]), (&json!(10000), &json!(true), &json!(0), &json!([400.0, 50000.0])));
        assert_eq!((&ps[1]["damage"], &ps[1]["exact"], &ps[1]["credit"], &ps[1]["blame"]), (&json!(10000), &json!(false), &json!(50000), &Value::Null));
        assert_eq!(ps[2]["blame"], Value::Null);
        assert_eq!(ps[3]["blame"], json!([400.0, 50000.0]));
        assert_eq!(ps[4]["blame"], json!([400.0, 50000.0]));
    }

    #[test]
    fn audit_b18_29_a_past_player_s_partial_damage_is_unknown() {
        let dir = std::env::temp_dir().join(format!("potato-radar-b18-29-{}", std::process::id()));
        let logs = dir.join("live-log");
        let cache = dir.join("history-results.json");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(&cache, r#"{"20261218_100000":{"result":"win","duration":600},"20261218_101500":{"result":"loss","duration":500}}"#).unwrap();
        let settled_log = concat!(
            r#"{"battle":{"allies":{"players":[{"account_id":"1","ship":{"id":"PASC010"}}]},"enemies":{"players":[{"account_id":"2","ship":{"id":"PBSD010"}},{"account_id":"3","ship":{"id":"PGSB010"}}]}}}"#,
            "\n",
            r#"{"clock":600.5,"live":{"settled":true,"stage":3,"sec":null,"p":null,"players":[{"account":1,"damage":85000,"exact":true,"credit":0},{"account":2,"damage":0,"exact":false,"credit":0},{"account":3,"damage":12000,"credit":500}]}}"#,
            "\n",
        );
        let unsettled_log = concat!(
            r#"{"battle":{"allies":{"players":[{"account_id":"1","ship":{"id":"PASC010"}}]},"enemies":{"players":[{"account_id":"2","ship":{"id":"PBSD010"}}]}}}"#,
            "\n",
            r#"{"clock":500.5,"live":{"stage":0,"sec":500,"p":0.4,"players":[{"account":1,"damage":40000,"exact":true,"credit":0},{"account":2,"damage":0,"exact":false,"credit":0}]}}"#,
            "\n",
        );
        std::fs::write(logs.join("20261218_100000.jsonl"), settled_log).unwrap();
        std::fs::write(logs.join("20261218_101500.jsonl"), unsettled_log).unwrap();
        let before = parse_battle_time("20261218_103000").unwrap();
        let got = recent_battles(&logs, &cache, before, 5_400);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(got.len(), 2);
        let by_id: HashMap<&str, Vec<(i64, bool, Option<i64>)>> = got
            .iter()
            .map(|b| (b.id.as_str(), b.players.iter().map(|p| (p.account, p.won, p.damage)).collect()))
            .collect();
        assert_eq!(by_id["20261218_100000"], vec![(1, true, Some(85000)), (2, false, None), (3, false, None)]);
        assert_eq!(by_id["20261218_101500"], vec![(1, false, Some(40000)), (2, true, None)]);
    }

    #[test]
    fn read_head_and_read_refresh_log_are_bounded_and_validate_ids() {
        let dir = std::env::temp_dir().join(format!("potato-radar-read-bounded-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let logs = dir.join("live-log");
        std::fs::create_dir_all(&logs).unwrap();

        let id_jsonl = "20261216_070733";
        let id_pack = "20261216_080844";
        let id_dir = "20261216_090955";
        let jsonl = "{\"battle\":{\"map\":\"14_Atlantic\"}}\n{\"clock\":1.5,\"live\":{\"p\":0.5,\"sec\":1}}\n";
        let pack_src = "{\"battle\":{\"map\":\"38_Canada\"}}\n{\"clock\":2.5,\"live\":{\"p\":0.6,\"sec\":2}}\n";
        let packed = log_pack::pack(pack_src.as_bytes()).unwrap();

        std::fs::write(logs.join(format!("{id_jsonl}.jsonl")), jsonl).unwrap();
        std::fs::write(logs.join(format!("{id_jsonl}.pack")), &packed).unwrap();
        std::fs::write(logs.join(format!("{id_pack}.pack")), &packed).unwrap();
        std::fs::write(logs.join("not_an_id.jsonl"), jsonl).unwrap();
        std::fs::create_dir(logs.join(format!("{id_dir}.pack"))).unwrap();

        assert_eq!(read_head(&logs, id_jsonl), Some(json!({ "battle": { "map": "14_Atlantic" } })));
        assert_eq!(read_refresh_log(&logs, id_jsonl).as_deref(), Some(jsonl.as_bytes()));
        assert_eq!(read_head(&logs, id_pack), Some(json!({ "battle": { "map": "38_Canada" } })));
        assert_eq!(read_refresh_log(&logs, id_pack).as_deref(), Some(pack_src.as_bytes()));

        for bad in ["../20261216_070733", "bad", ""] {
            assert_eq!(read_head(&logs, bad), None);
            assert_eq!(read_refresh_log(&logs, bad), None);
        }

        let jsonl_path = logs.join(format!("{id_jsonl}.jsonl"));
        assert_eq!(read_own_bounded(&jsonl_path, 4), None);
        assert_eq!(read_own_bounded(&jsonl_path, jsonl.len()).as_deref(), Some(jsonl.as_bytes()));

        // A non-plain entry at .jsonl must not fall back to a valid .pack beside it.
        std::fs::remove_file(&jsonl_path).unwrap();
        std::fs::create_dir(&jsonl_path).unwrap();
        assert_eq!(read_head(&logs, id_jsonl), None);
        assert_eq!(read_refresh_log(&logs, id_jsonl), None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn read_head_and_read_refresh_log_refuse_junction_dir_and_file() {
        let dir = std::env::temp_dir().join(format!("potato-radar-read-junc-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let (outside, data) = (dir.join("outside"), dir.join("data"));
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::create_dir_all(&data).unwrap();

        let id_jsonl = "20261216_070733";
        let id_pack = "20261216_080844";
        let jsonl = "{\"battle\":{\"map\":\"14_Atlantic\"}}\n{\"clock\":1.5,\"live\":{\"p\":0.5,\"sec\":1}}\n";
        let packed = log_pack::pack(jsonl.as_bytes()).unwrap();
        std::fs::write(outside.join(format!("{id_jsonl}.jsonl")), jsonl).unwrap();
        std::fs::write(outside.join(format!("{id_pack}.pack")), &packed).unwrap();

        let logs_link = data.join("live-log");
        crate::own::junction(&logs_link, &outside).unwrap();
        assert_eq!(read_head(&logs_link, id_jsonl), None);
        assert_eq!(read_refresh_log(&logs_link, id_jsonl), None);
        assert_eq!(read_head(&logs_link, id_pack), None);
        assert_eq!(read_refresh_log(&logs_link, id_pack), None);
        std::fs::remove_dir(&logs_link).unwrap();

        let logs2 = data.join("live-log2");
        std::fs::create_dir_all(&logs2).unwrap();
        let entry_link = logs2.join(format!("{id_jsonl}.jsonl"));
        crate::own::junction(&entry_link, &outside).unwrap();
        assert!(log_ids(&logs2).is_empty());
        assert_eq!(read_head(&logs2, id_jsonl), None);
        assert_eq!(read_refresh_log(&logs2, id_jsonl), None);

        // Even with a valid .pack beside the junction, reads must refuse to fall back.
        std::fs::write(logs2.join(format!("{id_jsonl}.pack")), &packed).unwrap();
        assert_eq!(read_head(&logs2, id_jsonl), None);
        assert_eq!(read_refresh_log(&logs2, id_jsonl), None);

        std::fs::remove_dir(&entry_link).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_log_shared_caches_lru_unpacks_review_once_and_invalidates() {
        static LOCK: Mutex<()> = Mutex::new(());
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("potato-radar-lru-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let logs = dir.join("live-log");
        std::fs::create_dir_all(&logs).unwrap();
        let sample = |map: &str| {
            format!(
                "{{\"battle\":{{\"map\":\"{map}\",\"mode\":\"pvp\",\"allies\":{{\"players\":[{{\"account_id\":\"1\",\"is_self\":true,\"name\":\"me\",\"ship\":{{\"id\":\"1\",\"kind\":\"Cruiser\",\"tier\":10}}}}]}},\"enemies\":{{\"players\":[]}}}}}}\n\
                 {{\"clock\":120.0,\"live\":{{\"sec\":120,\"p\":0.55,\"players\":[{{\"account\":1,\"team\":0,\"damage\":10000,\"exact\":true}}]}}}}\n"
            )
        };
        let ids = [
            "20261220_010101",
            "20261220_010102",
            "20261220_010103",
            "20261220_010104",
            "20261220_010105",
        ];
        for id in ids {
            let raw = sample("14_Atlantic");
            std::fs::write(logs.join(format!("{id}.pack")), log_pack::pack(raw.as_bytes()).unwrap()).unwrap();
        }
        // Reset global cache impact by loading fresh ids; count unpacks on review.
        let before = LOG_UNPACK_COUNT.load(std::sync::atomic::Ordering::Relaxed);
        let results = dir.join("history-results.json");
        let mut rows = Vec::new();
        let rev = review_for(&logs, ids[0], &[], &results, None, &mut rows, |_, _| {});
        assert!(rev.is_some());
        let after_review = LOG_UNPACK_COUNT.load(std::sync::atomic::Ordering::Relaxed);
        assert_eq!(after_review - before, 1, "review_for must unpack a .pack log exactly once");

        // Second call via curve/players/swings hits the LRU with zero additional unpacks.
        let a = read_log_shared(&logs, ids[0]).unwrap();
        assert!(curve(&logs, ids[0]).is_some());
        assert!(players(&logs, ids[0]).is_some());
        assert!(swings(&logs, ids[0]).is_some());
        assert_eq!(LOG_UNPACK_COUNT.load(std::sync::atomic::Ordering::Relaxed), after_review);
        assert!(Arc::ptr_eq(&a, &read_log_shared(&logs, ids[0]).unwrap()));

        // Fill 4 other entries to evict ids[0].
        for id in &ids[1..] {
            assert!(read_log_shared(&logs, id).is_some());
        }
        let after_fill = LOG_UNPACK_COUNT.load(std::sync::atomic::Ordering::Relaxed);
        assert_eq!(after_fill - after_review, 4);
        assert!(read_log_shared(&logs, ids[0]).is_some());
        assert_eq!(LOG_UNPACK_COUNT.load(std::sync::atomic::Ordering::Relaxed), after_fill + 1, "5th entry should evict oldest");

        // Updating the file length invalidates the cached bytes.
        let updated = sample("20_NE_two_brothers");
        let p = logs.join(format!("{}.jsonl", ids[0]));
        std::fs::write(&p, &updated).unwrap();
        let fresh = read_log_shared(&logs, ids[0]).unwrap();
        assert!(std::str::from_utf8(&fresh).unwrap().contains("20_NE_two_brothers"));

        // Invalid ids are rejected cleanly.
        assert!(read_log_shared(&logs, "../20261220_010101").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn list_negative_caches_unfinished_replay_and_redecodes_on_change() {
        static LOCK: Mutex<()> = Mutex::new(());
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("potato-radar-list-neg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let logs = dir.join("live-log");
        let replays = dir.join("replays");
        let defs = dir.join("defs");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::create_dir_all(&replays).unwrap();
        std::fs::create_dir_all(&defs).unwrap();
        let id = "20261220_020202";
        std::fs::write(
            logs.join(format!("{id}.jsonl")),
            "{\"battle\":{\"map\":\"14_Atlantic\",\"mode\":\"pvp\",\"allies\":{\"players\":[{\"account_id\":\"123\",\"is_self\":true,\"name\":\"me\",\"ship\":{\"id\":\"1\",\"kind\":\"Cruiser\",\"tier\":10}}]},\"enemies\":{\"players\":[{\"account_id\":\"456\",\"is_self\":false,\"name\":\"foe\",\"ship\":{\"id\":\"2\",\"kind\":\"Cruiser\",\"tier\":10}}]}}}\n",
        )
        .unwrap();
        let rep = replays.join(format!("{id}_test.wowsreplay"));
        std::fs::write(&rep, b"not-yet-finished-replay").unwrap();
        let results = dir.join("history-results.json");

        let before = REPLAY_DECODE_COUNT.with(|c| c.get());
        let r1 = list(&logs, std::slice::from_ref(&replays), &results, &defs);
        assert_eq!(r1.len(), 1);
        assert_eq!(REPLAY_DECODE_COUNT.with(|c| c.get()), before + 1);

        // Unchanged unfinished replay is skipped on the next list().
        let r2 = list(&logs, std::slice::from_ref(&replays), &results, &defs);
        assert_eq!(r2.len(), 1);
        assert_eq!(REPLAY_DECODE_COUNT.with(|c| c.get()), before + 1);

        // Growing the replay invalidates the negative cache and re-decodes once.
        std::fs::write(&rep, b"not-yet-finished-replay-longer").unwrap();
        let r3 = list(&logs, std::slice::from_ref(&replays), &results, &defs);
        assert_eq!(r3.len(), 1);
        assert_eq!(REPLAY_DECODE_COUNT.with(|c| c.get()), before + 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn finished_lesta_replay() -> Vec<u8> {
        let arena = json!({
            "clientVersionFromXml": "26,12,0,8873943",
            "playerName": "a",
            "vehicles": [{ "id": 1, "name": "a", "relation": 0, "shipId": 1 }],
            "matchGroup": "pvp",
            "playersPerTeam": 12
        });
        let results = json!({
            "arenaUniqueID": 1,
            "accountDBID": 7,
            "commonList": [1, 4622, 1797344620, 0, 9, 0, 0, 0, 600.0],
            "playersPublicInfo": { "7": [0, 0, 0, 0, 0, 0, 0] }
        });
        replay::with_results(&arena, &results)
    }

    fn cache_flags(log_dir: &Path, id: &str) -> (bool, bool, bool) {
        let lists = list_cache().lock().unwrap_or_else(|e| e.into_inner());
        let Some(d) = lists.iter().find(|d| d.dir == log_dir) else {
            return (false, false, false);
        };
        (d.heads.contains_key(id), d.unfinished.contains_key(id), d.owners.contains_key(id))
    }

    #[test]
    fn list_does_not_negative_cache_transient_permission_denied() {
        use anyhow::Context;

        let dir = std::env::temp_dir().join(format!("potato-radar-m16-perm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (logs, replays, defs) = (dir.join("live-log"), dir.join("replays"), dir.join("defs"));
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::create_dir_all(&replays).unwrap();
        std::fs::create_dir_all(&defs).unwrap();
        let results = dir.join("history-results.json");

        let id_head = "20261220_030301";
        let id_rep = "20261220_030302";
        let id_bad = "20261220_030303";
        std::fs::write(logs.join(format!("{id_head}.jsonl")), "{\"battle\":{\"map\":\"14_Atlantic\"}}\n").unwrap();
        std::fs::write(logs.join(format!("{id_rep}.jsonl")), "{\"battle\":{\"map\":\"58_RidgeNew\"}}\n").unwrap();
        std::fs::write(logs.join(format!("{id_bad}.jsonl")), "{\"battle\":{\"map\":\"20_NE_two_brothers\"}}\n").unwrap();
        std::fs::write(replays.join(format!("{id_rep}_ok.korablireplay")), finished_lesta_replay()).unwrap();
        std::fs::write(replays.join(format!("{id_bad}_bad.wowsreplay")), b"bad").unwrap();

        let (mut bad_replay_calls, mut bad_owner_calls) = (0usize, 0usize);
        let r1 = list_with(
            &logs,
            std::slice::from_ref(&replays),
            &results,
            &defs,
            |d, id, listing| {
                if id == id_head {
                    return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "locked")).context("head open");
                }
                try_first_line(d, id, listing)
            },
            |p| {
                if p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(id_rep)) {
                    return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "locked")).context("replay read");
                }
                bad_replay_calls += 1;
                Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "corrupt").into())
            },
            |p| {
                if p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(id_rep)) {
                    return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "locked"));
                }
                bad_owner_calls += 1;
                Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "truncated"))
            },
        );

        // id_head skipped and NOT negative-cached in heads.
        assert!(!r1.iter().any(|v| v["id"] == id_head));
        assert!(!cache_flags(&logs, id_head).0);

        // id_rep present with null result/account and NOT negative-cached in unfinished or owners.
        let rep_row = r1.iter().find(|v| v["id"] == id_rep).unwrap();
        assert_eq!((&rep_row["result"], &rep_row["duration"], &rep_row["account"]), (&Value::Null, &Value::Null, &Value::Null));
        assert_eq!(cache_flags(&logs, id_rep), (true, false, false));

        // Non-transient parse/EOF errors on id_bad ARE still negative-cached.
        assert_eq!(cache_flags(&logs, id_bad), (true, true, true));
        assert_eq!((bad_replay_calls, bad_owner_calls), (1, 1));

        // Second call with unchanged file stamps retries id_head / id_rep and skips id_bad.
        let r2 = list_with(
            &logs,
            std::slice::from_ref(&replays),
            &results,
            &defs,
            try_first_line,
            |p| {
                if p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(id_bad)) {
                    bad_replay_calls += 1;
                }
                replay::read(p)
            },
            |p| {
                if p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(id_bad)) {
                    bad_owner_calls += 1;
                }
                replay::try_owner_account(p)
            },
        );

        assert!(r2.iter().any(|v| v["id"] == id_head));
        let rep_row2 = r2.iter().find(|v| v["id"] == id_rep).unwrap();
        assert_eq!(
            (&rep_row2["result"], &rep_row2["duration"], &rep_row2["account"], &rep_row2["region"]),
            (&json!("win"), &json!(600), &json!(7), &json!("RU"))
        );
        assert!(cache_flags(&logs, id_head).0);
        assert_eq!(cache_flags(&logs, id_rep), (true, false, true));
        assert_eq!((bad_replay_calls, bad_owner_calls), (1, 1));

        // Read-time transient I/O errors through log_pack::head / listing_head (including past magic bytes)
        // must remain classified as transient, while EOF/corrupt errors are not.
        struct PrefixThenErr<'a> {
            prefix: &'a [u8],
            err: fn() -> std::io::Error,
        }
        impl Read for PrefixThenErr<'_> {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if !self.prefix.is_empty() {
                    let n = self.prefix.len().min(buf.len());
                    buf[..n].copy_from_slice(&self.prefix[..n]);
                    self.prefix = &self.prefix[n..];
                    return Ok(n);
                }
                Err((self.err)())
            }
        }
        for prefix in [&b""[..], &[0x28, 0xb5, 0x2f, 0xfd][..], &[0x1f, 0x8b, 0x08, 0x00][..]] {
            for err in [
                (|| std::io::Error::new(std::io::ErrorKind::PermissionDenied, "locked")) as fn() -> std::io::Error,
                || std::io::Error::from_raw_os_error(32),
                || std::io::Error::from_raw_os_error(33),
            ] {
                let e1 = log_pack::head(PrefixThenErr { prefix, err }).unwrap_err();
                assert!(transient_anyhow_io(&e1), "head should preserve transient io error: {e1:#}");
                let e2 = log_pack::listing_head(PrefixThenErr { prefix, err }).unwrap_err();
                assert!(transient_anyhow_io(&e2), "listing_head should preserve transient io error: {e2:#}");
            }
        }
        let eof = log_pack::head(std::io::Cursor::new(&b""[..])).unwrap_err();
        assert!(!transient_anyhow_io(&eof));
        let bad = log_pack::head(std::io::Cursor::new(&b"not-a-pack"[..])).unwrap_err();
        assert!(!transient_anyhow_io(&bad));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn list_does_not_negative_cache_sharing_violation_locks() {
        use std::os::windows::fs::OpenOptionsExt;

        let dir = std::env::temp_dir().join(format!("potato-radar-m16-lock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (logs, replays, defs) = (dir.join("live-log"), dir.join("replays"), dir.join("defs"));
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::create_dir_all(&replays).unwrap();
        std::fs::create_dir_all(&defs).unwrap();

        let id_jsonl = "20261220_040401";
        let id_pack_full = "20261220_040402";
        let id_pack_listing = "20261220_040403";
        let id_replay = "20261220_040404";

        let line = "{\"battle\":{\"map\":\"14_Atlantic\"}}\n";
        let packed = log_pack::pack(line.as_bytes()).unwrap();
        let jsonl_path = logs.join(format!("{id_jsonl}.jsonl"));
        let pack_full_path = logs.join(format!("{id_pack_full}.pack"));
        let pack_listing_path = logs.join(format!("{id_pack_listing}.pack"));
        let rep_log_path = logs.join(format!("{id_replay}.jsonl"));
        let rep_path = replays.join(format!("{id_replay}_test.korablireplay"));

        std::fs::write(&jsonl_path, line).unwrap();
        std::fs::write(&pack_full_path, &packed).unwrap();
        std::fs::write(&pack_listing_path, &packed).unwrap();
        std::fs::write(&rep_log_path, line).unwrap();
        std::fs::write(&rep_path, finished_lesta_replay()).unwrap();

        // Mark id_pack_listing as already cached in results so list() takes the log_pack::listing_head path.
        let results = dir.join("history-results.json");
        std::fs::write(&results, json!({ id_pack_listing: { "result": "win", "duration": 500 } }).to_string()).unwrap();

        // Exclusively lock files (share_mode(0) => ERROR_SHARING_VIOLATION on open, while symlink_metadata succeeds).
        let lock_exclusive = |p: &Path| std::fs::OpenOptions::new().read(true).share_mode(0).open(p).unwrap();
        let h_jsonl = lock_exclusive(&jsonl_path);
        let h_pack_full = lock_exclusive(&pack_full_path);
        let h_pack_listing = lock_exclusive(&pack_listing_path);
        let h_rep = lock_exclusive(&rep_path);

        let r1 = list(&logs, std::slice::from_ref(&replays), &results, &defs);
        assert!(!r1.iter().any(|v| v["id"] == id_jsonl));
        assert!(!r1.iter().any(|v| v["id"] == id_pack_full));
        assert!(!r1.iter().any(|v| v["id"] == id_pack_listing));
        let rep_locked = r1.iter().find(|v| v["id"] == id_replay).unwrap();
        assert_eq!((&rep_locked["result"], &rep_locked["duration"], &rep_locked["account"]), (&Value::Null, &Value::Null, &Value::Null));

        assert!(!cache_flags(&logs, id_jsonl).0);
        assert!(!cache_flags(&logs, id_pack_full).0);
        assert!(!cache_flags(&logs, id_pack_listing).0);
        assert_eq!(cache_flags(&logs, id_replay), (true, false, false));

        // Release locks without modifying any file (identical len and mtime stamps).
        drop((h_jsonl, h_pack_full, h_pack_listing, h_rep));

        let r2 = list(&logs, std::slice::from_ref(&replays), &results, &defs);
        assert!(r2.iter().any(|v| v["id"] == id_jsonl));
        assert!(r2.iter().any(|v| v["id"] == id_pack_full));
        assert!(r2.iter().any(|v| v["id"] == id_pack_listing));
        let rep_unlocked = r2.iter().find(|v| v["id"] == id_replay).unwrap();
        assert_eq!(
            (&rep_unlocked["result"], &rep_unlocked["duration"], &rep_unlocked["account"], &rep_unlocked["region"]),
            (&json!("win"), &json!(600), &json!(7), &json!("RU"))
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
