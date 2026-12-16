//! The battles the radar has followed (`live-log\<yyyymmdd_hhmmss>.jsonl`, written by `radar-cli serve`), each
//! with how it ended.

use crate::live::{due, model::Blame, replay, swings};
use crate::log_pack;
use crate::win::Token;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

/// Newest first, one `{id, battle, result, duration}` per log. `battle` is the log's first line as stored;
/// `result` ("win" | "loss" | "draw") and `duration` (seconds) come from the finished replay `<id>_*.wowsreplay`
/// in one of `replay_dirs` and are null until the client has written the results into it.
/// Results found are kept in `cache`, a JSON object by id: the game only keeps its newest replays.
/// Logs that cannot be read are skipped.
pub fn list(log_dir: &Path, replay_dirs: &[PathBuf], cache: &Path) -> Vec<Value> {
    // A replay may be gone for good: never replace unreadable results with just the ones still on disk.
    let saved = match std::fs::read(cache) {
        Ok(bytes) => serde_json::from_slice::<Map<String, Value>>(&bytes).ok(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(Map::new()),
        Err(_) => None,
    };
    let writable = saved.is_some();
    let mut known = saved.unwrap_or_default();
    let before = known.len();
    let mut out = Vec::new();
    for id in log_ids(log_dir) {
        let Some(battle) = first_battle(log_dir, &id) else { continue };
        // Bot-filled random battles recorded by older versions are hidden from history.
        if battle["mode"].as_str() == Some("pvp") && battle_has_bots(&battle) {
            continue;
        }
        // shortcut: a replay that never gets results (game closed mid-battle) is decoded again on every call,
        // remember its size here if the history tab ever feels slow
        if !known.contains_key(&id) {
            if let Some((result, duration)) = find_replay(replay_dirs, &id).and_then(|f| replay::read(&f).ok()).and_then(|(_, stream)| replay::outcome(&replay::results(&stream)?)) {
                known.insert(id.clone(), json!({ "result": result, "duration": duration }));
            }
        }
        let (mut account, mut region, _) = battle_owner(&battle);
        if account.is_none() {
            account = find_replay(replay_dirs, &id).and_then(|f| replay::owner_account(&f));
        }
        if region.is_none() {
            region = account.and_then(crate::game::Region::from_account);
        }
        let found = known.get(&id);
        out.push(json!({ "id": id, "battle": battle, "result": found.map(|f| &f["result"]), "duration": found.map(|f| &f["duration"]), "account": account, "region": region }));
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
    let log = read_log(log_dir, id)?;
    // neither the first line (the battle) nor a last one still being written is a frame
    let points: Vec<_> = log.split(|b| *b == b'\n').filter_map(|line| serde_json::from_slice::<Frame>(line).ok()).filter_map(|f| Some((f.live.sec?, f.live.p?))).filter(|(s, p)| s.is_finite() && p.is_finite()).collect();
    (!points.is_empty()).then_some(points)
}

/// What every player of one past battle did: the `live.players` of its last frame that has them, which is the settled one
/// once there is one (`Settler`; the game's own frames after the battle have none). None when there is no such log, or it is from before 2026-12-11 06:09, when they were not kept yet.
pub fn players(log_dir: &Path, id: &str) -> Option<Value> {
    let log = read_log(log_dir, id)?;
    let found = lines_back(&log).filter_map(|mut v| Some(v.get_mut("live")?.get_mut("players")?.take())).find(|p| p.as_array().is_some_and(|a| !a.is_empty()));
    found
}

/// `players`, each with what he should have dealt and how he compares (`due::fill`). A frame logged with them is
/// returned as it is; one from before 2026-12-12 is judged now: the settled one over the battle's length (from
/// `results`, the cache `list` keeps; else the last second logged), any other by the damage seen until it.
pub fn players_judged(log_dir: &Path, id: &str, ctx: &due::Ctx, results: &Path) -> Option<Value> {
    let log = read_log(log_dir, id)?;
    let mut live = lines_back(&log).filter_map(|mut v| Some(v.get_mut("live")?.take())).find(|l| l["players"].as_array().is_some_and(|a| !a.is_empty()))?;
    let settled = live["settled"] == true;
    let mut players = live["players"].take();
    let list = players.as_array_mut()?;
    if list.iter().all(|p| p["band"].is_null()) {
        let logged = || lines_back(&log).find_map(|v| v["live"]["sec"].as_f64());
        let kept = || serde_json::from_str::<Value>(&std::fs::read_to_string(results).ok()?).ok()?[id]["duration"].as_f64();
        let seconds = if settled { kept().or_else(logged) } else { live["sec"].as_f64().or_else(logged) };
        if let Some((seconds, battle)) = seconds.zip(first_battle(log_dir, id)) {
            due::fill(list, &battle, ctx, seconds / 60.0, settled);
        }
    }
    Some(players)
}

/// Where the win probability of one past battle swung and why (`swings::swings` over its logged frames); None when
/// there is no such log.
pub fn swings(log_dir: &Path, id: &str) -> Option<Vec<swings::Swing>> {
    let log = read_log(log_dir, id)?;
    let frames: Vec<swings::Frame> = log.split(|b| *b == b'\n').skip(1).filter_map(|line| serde_json::from_value(serde_json::from_slice::<Value>(line).ok()?.get_mut("live")?.take()).ok()).collect();
    Some(swings::swings(&frames))
}

/// One past battle told again (`review::review`): from its log, the cache of results `list` keeps, the replay while it
/// is still in one of `replay_dirs`, and the user's own battles. None when there is no such log.
pub fn review(log_dir: &Path, id: &str, replay_dirs: &[PathBuf], results: &Path, rows: &[crate::recent::Row], ctx: Option<&due::Ctx>) -> Option<crate::review::Review> {
    #[derive(Deserialize)]
    struct Line {
        live: crate::review::Frame,
    }
    let log = read_log(log_dir, id)?;
    let battle = first_battle(log_dir, id)?;
    let frames: Vec<_> = log.split(|b| *b == b'\n').skip(1).filter_map(|line| Some(serde_json::from_slice::<Line>(line).ok()?.live)).collect();
    let judged = ctx.map_or_else(|| players(log_dir, id), |ctx| players_judged(log_dir, id, ctx, results));
    let players: Vec<crate::review::Did> = judged.and_then(|p| serde_json::from_value(p).ok()).unwrap_or_default();
    let replay = find_replay(replay_dirs, id).and_then(|f| replay::read(&f).ok()).and_then(|(arena, stream)| Some((arena, replay::results(&stream)?)));
    let kept = std::fs::read_to_string(results).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).map(|mut all| all[id].take());
    let end = |v: &Value| Some((["win", "loss", "draw"].into_iter().find(|r| v["result"] == *r)?, v["duration"].as_f64()?));
    let end = kept.as_ref().and_then(end).or_else(|| replay.as_ref().and_then(|r| replay::outcome(&r.1)).map(|(result, seconds)| (result, seconds as f64)));
    let results = replay.as_ref().and_then(|(arena, results)| Some((results, crate::recent::digest::columns_of(arena, results)?)));
    Some(crate::review::review(&crate::review::Input { battle: &battle, frames: &frames, players: &players, end, results, rows, id, ctx }))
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
    /// The last look found nothing to settle: `pack` may take one log.
    idle: bool,
    /// Logs `pack` is not to look at again before then: not over yet, or the packing failed.
    later: HashMap<String, Instant>,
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
        Self { logs, replays, blame, due: None, done: Default::default(), tried: Default::default(), looked: None, seen: None, idle: false, later: Default::default() }
    }

    pub fn with_seen(mut self, seen: std::sync::Arc<crate::seen::Table>) -> Self {
        self.seen = Some(seen);
        self
    }

    pub fn with_due(mut self, expected: PathBuf) -> Self {
        self.due = Some(expected);
        self
    }

    /// To be called all the time: looks every two seconds whether the game has written a replay that a log still waits for
    /// (2 to 4 s after the battle; for one left early, when the game next gets to it, up to a battle later). Settles at
    /// most one log per call, and returns its id and the frame added to it.
    pub fn poll(&mut self) -> Option<(String, String)> {
        if self.looked.is_some_and(|t| t.elapsed() < Duration::from_secs(2)) {
            return None;
        }
        self.looked = Some(Instant::now());
        for id in log_ids(&self.logs).into_iter().take(NEWEST) {
            if self.done.contains(&id) {
                continue;
            }
            // a packed log is closed: a line added now would start a .jsonl with nothing else in it
            if !log_file(&self.logs, &id).exists() {
                self.done.insert(id);
                continue;
            }
            let Some(file) = find_replay(std::slice::from_ref(&self.replays), &id) else { continue };
            let Some(now) = file.metadata().ok().and_then(|m| Some((m.len(), m.modified().ok()?))) else { continue };
            if self.tried.insert(id.clone(), now) == Some(now) {
                continue;
            }
            let Some(log) = read_log(&self.logs, &id) else { continue };
            let Some(last) = unsettled(&log) else {
                self.done.insert(id);
                continue;
            };
            let Some((arena, results)) = replay::read(&file).ok().and_then(|(arena, stream)| Some((arena, replay::results(&stream)?))) else { continue };
            if let Some(seen) = &self.seen {
                seen.record(&arena, &results, &id);
            }
            let battle = first_battle(&self.logs, &id).unwrap_or_default();
            let Some(mut line) = settle(last, &battle, &results, self.blame.as_ref()) else {
                eprintln!("{id}: 结算里找不到伤害或经验，留着现在的数");
                continue;
            };
            // read when a battle is settled, not at the start: the first battle after an install downloads the expected values
            if let Some((ctx, (_, seconds))) = self.due.as_ref().and_then(|expected| due::Ctx::load(expected)).zip(replay::outcome(&results)) {
                line = judged(&line, &battle, &ctx, seconds as f64 / 60.0).unwrap_or(line);
            }
            // a log cut off in the middle of a line (the program was killed) must not swallow this one
            let gap = if log.ends_with(b"\n") { "" } else { "\n" };
            let added = std::fs::OpenOptions::new().append(true).open(log_file(&self.logs, &id)).and_then(|mut f| f.write_all(format!("{gap}{line}\n").as_bytes()));
            if let Err(e) = added {
                eprintln!("{id}: 结算伤害没写进留底: {e}");
                continue;
            }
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
        if !std::mem::take(&mut self.idle) {
            return None;
        }
        let now = Instant::now();
        for (n, id) in log_ids(&self.logs).into_iter().enumerate() {
            if id == current || self.later.get(&id).is_some_and(|t| *t > now) {
                continue;
            }
            let file = log_file(&self.logs, &id);
            // no .jsonl: packed already
            let Some(quiet) = file.metadata().ok().and_then(|m| m.modified().ok()?.elapsed().ok()) else { continue };
            if quiet < QUIET {
                continue;
            }
            let Some(log) = read_log(&self.logs, &id) else { continue };
            if n < NEWEST && quiet < STALE && unsettled(&log).is_some() {
                self.later.insert(id, now + QUIET);
                continue;
            }
            return match pack_log(&file, &log, log_pack::pack) {
                Ok(size) => {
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

/// Puts the packed form of the log at `file`, whose bytes are `log`, beside it (`pack` makes it) and removes `file`:
/// only after the packed file, read back from the disk, has given every frame again, and only if `file` has not grown
/// meanwhile. Returns the packed size; after an error the log is as it was.
fn pack_log(file: &Path, log: &[u8], pack: impl Fn(&[u8]) -> anyhow::Result<Vec<u8>>) -> anyhow::Result<usize> {
    let (packed_file, tmp) = (file.with_extension("pack"), file.with_extension("pack.tmp"));
    let packed = pack(log)?;
    let written = (|| {
        let mut out = std::fs::File::create(&tmp)?;
        out.write_all(&packed)?;
        out.sync_all()?; // on the disk before the original goes
        log_pack::same(log, &log_pack::unpack(&std::fs::read(&tmp)?)?)?;
        anyhow::ensure!(file.metadata()?.len() == log.len() as u64, "日志又多了内容");
        Ok(std::fs::rename(&tmp, &packed_file)?)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written?;
    std::fs::remove_file(file)?;
    Ok(packed.len())
}

/// The last frame with players, at the clock of the last frame of all; None when the log is settled or has no players.
/// A log settled before 2026-12-12 has no experience in it yet, and is taken up again.
fn unsettled(log: &[u8]) -> Option<Value> {
    let mut clock = None;
    for mut frame in lines_back(log) {
        clock = clock.or(frame["clock"].as_f64());
        if let Some(players) = frame["live"]["players"].as_array().filter(|a| !a.is_empty()) {
            if players.iter().any(|p| p["xp"].is_number()) {
                return None;
            }
            frame["clock"] = json!(clock);
            return Some(frame);
        }
    }
    None
}

/// `last` as the frame that closes the log of `battle`; None when the results' damage cannot be found, or when it has been
/// settled already and there is no experience to add.
fn settle(mut last: Value, battle: &Value, results: &Value, blame: Option<&Blame>) -> Option<String> {
    let live = &mut last["live"];
    let (xp, sunk) = (replay::final_xp(results), replay::final_sunk(results));
    if xp.is_none() && live["settled"] == true {
        return None;
    }
    let players = live["players"].as_array_mut()?;
    let seen: Vec<_> = players.iter().filter_map(|p| Some((p["account"].as_i64()?, p["damage"].as_i64()?))).collect();
    let damage = replay::final_damage(results, &seen)?;
    let spot = replay::final_spot(results, &seen);
    let tokens = tokens(battle);
    for p in players {
        let Some((account, d)) = p["account"].as_i64().and_then(|a| Some((a, damage.get(&a)?))) else { continue };
        (p["damage"], p["exact"]) = (json!(d), json!(true));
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
        } else if p["blame"][1].as_f64().zip(blame).is_some_and(|(usual, blame)| blame.cleared(usual, *d as f64)) {
            p["blame"] = Value::Null; // no experience to go by: he did his share after all
        }
    }
    // as after any battle: no time, no chance, nothing to weigh
    for (key, value) in [("settled", json!(true)), ("stage", json!(3)), ("sec", Value::Null), ("p", Value::Null), ("risk", Value::Null), ("ship_weights", json!([])), ("zone_weights", json!([]))] {
        live[key] = value;
    }
    last["clock"] = json!(last["clock"].as_f64()? + 1.0); // the windows tell a new frame by its clock
    Some(last.to_string())
}

/// The settled frame `line` with every player's due, ratio and band over the `minutes` the battle lasted.
fn judged(line: &str, battle: &Value, ctx: &due::Ctx, minutes: f64) -> Option<String> {
    let mut frame: Value = serde_json::from_str(line).ok()?;
    due::fill(frame["live"]["players"].as_array_mut()?, battle, ctx, minutes, true);
    Some(frame.to_string())
}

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

/// Battle ids in the log folder, newest first: the logs as `serve` writes them and the packed ones.
fn log_ids(log_dir: &Path) -> Vec<String> {
    let name = |e: std::fs::DirEntry| e.file_name().to_str().and_then(|n| n.strip_suffix(".jsonl").or(n.strip_suffix(".pack"))).map(str::to_owned);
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

pub fn read_log(log_dir: &Path, id: &str) -> Option<Vec<u8>> {
    // the id comes from a URL and becomes a file name: yyyymmdd_hhmmss and nothing else
    if id.len() != 15 || !id.bytes().enumerate().all(|(i, b)| if i == 8 { b == b'_' } else { b.is_ascii_digit() }) {
        return None;
    }
    read_file(&log_file(log_dir, id))
}

/// The `battle` object of a log's first line.
pub(crate) fn first_battle(log_dir: &Path, id: &str) -> Option<Value> {
    let (file, mut line) = (log_file(log_dir, id), String::new());
    match std::fs::File::open(&file) {
        Ok(log) => drop(std::io::BufReader::new(log).read_line(&mut line).ok()?),
        Err(_) => line = String::from_utf8(log_pack::head(std::fs::File::open(file.with_extension("pack")).ok()?).ok()?).ok()?,
    }
    let battle = serde_json::from_str::<Value>(&line).ok()?.get_mut("battle")?.take();
    battle.is_object().then_some(battle)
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

/// Recording player's account id from the log of `id`, if recorded.
pub fn battle_account(log_dir: &Path, id: &str) -> Option<i64> {
    first_battle(log_dir, id).and_then(|b| battle_owner(&b).0)
}

/// `<id>_*.wowsreplay` directly in one of `dirs` or one folder down (Steam installs keep a folder per version).
fn find_replay(dirs: &[PathBuf], id: &str) -> Option<PathBuf> {
    let prefix = format!("{id}_");
    let entries = |dir: &Path| std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).collect::<Vec<_>>();
    dirs.iter().flat_map(|d| entries(d)).flat_map(|p| if p.is_dir() { entries(&p) } else { vec![p] }).find(|p| {
        p.extension().is_some_and(|x| x == "wowsreplay") && p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(&prefix))
    })
}

fn civil_secs(y: i64, m: i64, d: i64, hh: i64, mm: i64, ss: i64) -> Option<i64> {
    let valid = (1..=12).contains(&m) && (1..=31).contains(&d) && hh <= 23 && mm <= 59 && ss <= 59;
    valid.then(|| crate::civil::unix(y, m, d, hh, mm, ss))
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
    if p.len() == 6 {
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
        let age = before_secs - start_secs;
        if age <= 0 || age > window_secs {
            continue;
        }
        let Some(res) = known.get(&id) else { continue };
        let Some(result) = res["result"].as_str() else { continue };
        let dur = res["duration"].as_i64().filter(|&d| d > 0).unwrap_or(900);
        let end_secs = start_secs + dur;
        if end_secs > before_secs {
            continue;
        }
        let Some(battle) = first_battle(log_dir, &id) else { continue };
        let dmg: HashMap<i64, i64> = players(log_dir, &id).and_then(|v| v.as_array().cloned()).into_iter().flatten().filter_map(|p| Some((p["account"].as_i64()?, p["damage"].as_i64()?))).collect();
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
    fn a_settled_log_ends_with_the_real_damage() {
        let log = concat!(
            r#"{"battle":{}}"#, "\n",
            r#"{"clock":600.5,"live":{"stage":0,"sec":570,"p":0.4,"ship_weights":[1],"players":[{"account":1,"damage":1000,"sunk":200,"blame":[400.0,30000.0]},{"account":2,"damage":2000,"sunk":210,"blame":[400.0,30000.0]},{"account":3,"damage":500,"sunk":null,"blame":null},{"account":null,"damage":7,"sunk":null,"blame":null}]}}"#, "\n",
            r#"{"clock":605.5,"live":{"stage":3,"sec":null,"p":null,"players":[]}}"#, "\n");
        // results of a client whose experience column is not found: the damage alone. The 战犯 mark is judged again by
        let results = json!({ "playersPublicInfo": { "1": [1, 1000], "2": [2, 2000], "3": [3, 90000] } });
        let line = settle(unsettled(log.as_bytes()).unwrap(), &Value::Null, &results, None).unwrap();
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
        assert!(settle(again(), &Value::Null, &results, None).is_none());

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
        let line = settle(last, &Value::Null, &results, None).unwrap();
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
        let got: Value = serde_json::from_str(&settle(unsettled(log.as_bytes()).unwrap(), &Value::Null, &results, None).unwrap()).unwrap();
        let spot: Vec<_> = got["live"]["players"].as_array().unwrap().iter().map(|p| p["spot"].clone()).collect();
        assert_eq!(spot, [json!(31000), json!(0), json!(7), Value::Null]);
        // and a packed log gives it back
        let unpacked = crate::log_pack::unpack(&crate::log_pack::pack(format!("{log}{got}\n").as_bytes()).unwrap()).unwrap();
        let last: Value = serde_json::from_slice(unpacked.split(|b| *b == b'\n').filter(|l| !l.is_empty()).next_back().unwrap()).unwrap();
        assert_eq!(last["live"]["players"][0]["spot"], json!(31000));

        // now it is settled for good; and without players there is nothing to settle
        assert!(unsettled(format!("{log}{line}\n").as_bytes()).is_none());
        assert!(unsettled(b"{\"battle\":{}}\n{\"clock\":1,\"live\":{\"p\":0.5}}\n").is_none());
    }

    /// A log folder of its own, and what writes a log into it whose last line is `age` seconds old.
    fn aged_logs(name: &str) -> (PathBuf, impl Fn(&str, &str, u64)) {
        let dir = std::env::temp_dir().join(format!("potato-radar-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let logs = dir.clone();
        (dir, move |id: &str, log: &str, age: u64| {
            let file = log_file(&logs, id);
            std::fs::write(&file, log).unwrap();
            std::fs::File::options().write(true).open(file).unwrap().set_modified(SystemTime::now() - Duration::from_secs(age)).unwrap();
        })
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
        let read = |id: &str| (curve(&dir, id), players(&dir, id), swings(&dir, id), read_log(&dir, id), list(&dir, &[], &dir.join("none.json")));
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
        assert_eq!(before.4.len(), 6);

        // a .jsonl beside the packed one is the log: `serve` has written the battle again
        write("20261210_100000", &open, 3600);
        assert_eq!(read_log(&dir, "20261210_100000").as_deref(), Some(open.as_bytes()));
        assert_eq!(list(&dir, &[], &dir.join("none.json")).len(), 6);
        // and a packed file that is cut off is no log, and stays where it is
        std::fs::remove_file(log_file(&dir, "20261210_100000")).unwrap();
        let whole = std::fs::read(dir.join("20261210_140000.pack")).unwrap();
        std::fs::write(dir.join("20261210_140000.pack"), &whole[..whole.len() / 2]).unwrap();
        assert_eq!((curve(&dir, "20261210_140000"), read_log(&dir, "20261210_140000")), (None, None));
        assert!(dir.join("20261210_140000.pack").exists());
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
        std::fs::create_dir(file.with_extension("pack.tmp")).unwrap(); // nothing can be written there
        assert!(settler.poll().is_none() && settler.pack("").is_none());
        std::fs::remove_dir(file.with_extension("pack.tmp")).unwrap();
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
        assert_eq!(list(&dir, &[], &dir.join("results.json")).len(), 1);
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
        // the Atlantic replay is long gone (the game keeps 30): its result has to come from the cache
        let cache = dir.join("history-results.json");
        std::fs::write(&cache, r#"{"20261210_144042":{"result":"win","duration":970}}"#).unwrap();

        let got = list(&logs, &[dir.join("no-replays-here")], &cache);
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
        let got = list(&logs, &[replays], &dir.join("results.json"));
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!((&got[0]["account"], &got[0]["region"]), (&json!(2_031_646_775), &json!("ASIA")));
        assert_eq!((&got[1]["account"], &got[1]["region"]), (&json!(676_290_577), &json!("EU")));
    }

    #[test]
    fn list_filters_out_bot_filled_random_battles() {
        let dir = std::env::temp_dir().join(format!("potato-radar-history-bots-{}", std::process::id()));
        let logs = dir.join("live-log");
        std::fs::create_dir_all(&logs).unwrap();
        let human = r#"{"battle":{"mode":"pvp","allies":{"players":[{"is_self":true,"account_id":"2031646775","name":"gabale","status":"ready"}]}}}"#;
        let bot_pvp = r#"{"battle":{"mode":"pvp","allies":{"players":[{"is_self":true,"account_id":"2031646775","name":"gabale","status":"ready"}]},"enemies":{"players":[{"name":":Bot_01:","status":"bot"}]}}}"#;
        let coop = r#"{"battle":{"mode":"cooperative","enemies":{"players":[{"name":":Bot_01:","status":"bot"}]}}}"#;
        std::fs::write(logs.join("20261216_100000.jsonl"), format!("{human}\n")).unwrap();
        std::fs::write(logs.join("20261216_110000.jsonl"), format!("{bot_pvp}\n")).unwrap();
        std::fs::write(logs.join("20261216_120000.jsonl"), format!("{coop}\n")).unwrap();
        let got = list(&logs, &[], &dir.join("results.json"));
        std::fs::remove_dir_all(&dir).unwrap();
        let ids: Vec<_> = got.iter().map(|v| v["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["20261216_120000", "20261216_100000"]);
    }
}
