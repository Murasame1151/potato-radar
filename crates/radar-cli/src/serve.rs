//! `radar-cli serve`: waits for each battle the game starts, serves it over HTTP, and keeps the history and the
//! recent battles beside it.
use crate::backup::Backup;
use crate::feed::Plans;
use crate::{http, import, learn, models_dir, one_battle};
use anyhow::{Context, Result};
use radar_core::history::{self, Settler};
use radar_core::recent::store::{Progress, Store};
use radar_core::recent::{summary, Log, Row};
use radar_core::{arena, expected, fetch, game, live, seen, ships};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

#[derive(Default)]
pub(crate) struct Served {
    pub(crate) battle: Option<String>,
    /// Every live line of the current battle, oldest first.
    pub(crate) live: Vec<String>,
    /// What `live::swings` reads of those lines.
    pub(crate) frames: Vec<live::swings::Frame>,
    /// Set by POST /refresh until `one_battle` has seen it.
    pub(crate) refresh: bool,
    /// The battle on show is still looking players up and writing them to the cache: the replay import waits.
    pub(crate) fetching: bool,
}

pub(crate) async fn serve(game_dir: &Path, region: game::Region, data: &Path, opts: fetch::Options, port: u16, personal: bool) -> Result<()> {
    let state = Arc::new(Mutex::new(Served::default()));
    let listener = TcpListener::bind(("127.0.0.1", port)).with_context(|| format!("端口 {port} 用不了"))?;
    let (log_dir, models, expected) = (data.join("live-log"), models_dir(data), data.join("expected.json"));
    std::fs::create_dir_all(&log_dir)?;
    // one table for both who add to it: the sync of finished replays and the settling of the battle just played
    let table = Arc::new(seen::Table::open(data.join(seen::FILE)));
    let store = Arc::new(Recent::open(Store::open(data.join("recent.jsonl")).with_seen(table.clone())));
    // 「导入录像」: the clicks, and how far the import is
    let (kick, kicked) = tokio::sync::mpsc::unbounded_channel();
    let importing = Arc::new(import::Status::default());
    let replays = vec![game_dir.join("replays"), data.join("model").join("replays")];
    // the personal correction learns from the replays already in the game folder now, and from each battle once it is settled
    let learner = personal.then(|| learn::Learner::new(game_dir, data, region, models.clone()));
    // what an import works with, for 录像回放 as well: set once the models are loaded
    let viewing: Arc<std::sync::OnceLock<Arc<import::Cfg>>> = Arc::default();
    {
        let (state, store, importing, clicked) = (state.clone(), store.clone(), importing.clone(), importing.clone());
        // finished replays: the game's own folder, and the model archive that outlives the game's 30-replay cap
        let (logs, replays, results) = (log_dir.clone(), replays.clone(), data.join("history-results.json"));
        let expected = expected.clone();
        // the first sync reads every replay (seconds): on its own thread, requests meanwhile get the rows already on disk
        {
            let (store, replays, logs) = (store.clone(), replays.clone(), logs.clone());
            std::thread::spawn(move || {
                store.sync(&mut store.store.lock().unwrap(), &replays, &logs);
                store.ready.store(true, Ordering::Release);
            });
        }
        let data = data.to_path_buf();
        // /history keeps the results it finds in a file that an imported backup adds to as well: one at a time
        let listing = Arc::new(Mutex::new(()));
        let backup = Arc::new(Backup::new(data.clone(), store.clone(), listing.clone(), learner.clone()));
        let viewing = viewing.clone();
        let long = move |path: &str, body: &str| -> Option<http::Job> {
            let import = match path {
                "/backup/export" => false,
                "/backup/import" => true,
                // 录像回放 (实验): the body is the replay's path
                "/replay-view" => {
                    let (cfg, file) = (viewing.clone(), PathBuf::from(body));
                    return Some(Box::new(move || import::view(cfg.get(), &file)));
                }
                _ => return None,
            };
            let (backup, zip) = (backup.clone(), PathBuf::from(body));
            Some(Box::new(move || backup.run(import, &zip, local_time())))
        };
        // read from disk on every call: the past battles with their results, or one battle's win-rate curve or players
        let history = move |path: &str| {
            if path == "/recent" {
                return Some(recent(&store, &importing, &replays, &data, &local_now()).to_string());
            }
            match path.strip_prefix("/history")? {
                "" => {
                    let _held = listing.lock().unwrap_or_else(|e| e.into_inner());
                    Some(serde_json::Value::Array(history::list(&logs, &replays, &results)).to_string())
                }
                one => match one.strip_prefix('/')?.split_once('/')? {
                    (id, "curve") => Some(serde_json::json!(history::curve(&logs, id)?).to_string()),
                    (id, "players") => Some(match live::due::Ctx::load(&expected) {
                        Some(ctx) => history::players_judged(&logs, id, &ctx, &results),
                        None => history::players(&logs, id),
                    }?.to_string()),
                    (id, "swings") => Some(serde_json::json!(history::swings(&logs, id)?).to_string()),
                    (id, "review") => {
                        let (ctx, rows) = (live::due::Ctx::load(&expected), store.rows.lock().unwrap().clone());
                        Some(serde_json::json!(history::review(&logs, id, &replays, &results, &rows, ctx.as_ref())?).to_string())
                    }
                    _ => None,
                },
            }
        };
        let import = move || {
            clicked.begin();
            _ = kick.send(());
        };
        std::thread::spawn(move || http::http(listener, &state, history, import, long));
    }
    eprintln!("http://127.0.0.1:{port}/battle 和 /live；游戏目录 {}；等待对局…", game_dir.display());
    // At every start and beside everything else (the user, 2026-12-12: "船强弱和船表可以在每次启动的时候自己去拉取更新"):
    // the whole encyclopedia, so that a ship released since this program was built is known before the first battle
    // that has it; and ShipTool's table of how strong each ship is, which changes with every game version. A failure
    // costs nothing: the catalogue on disk and the table on disk or built in stay in use. Battles read both afresh.
    {
        let (file, table, wg) = (data.join("ships-extra.json"), radar_core::shiptool::file(data), fetch::Clients::new()?.wg);
        // each on its own: the encyclopedia is eleven slow pages, ShipTool three quick requests
        let http = wg.clone();
        tokio::spawn(async move {
            match radar_core::shiptool::refresh(&http, region, &table).await {
                Ok(t) => eprintln!("船的强弱表更新了：ShipTool {} 版，{} 条船", t.version, t.ships.len()),
                Err(e) => eprintln!("船的强弱表更新失败，沿用已有的: {e:#}"),
            }
        });
        tokio::spawn(async move {
            match ships::Catalog::load(Some(file)).fill_all(&wg, region).await {
                Ok(added) => eprintln!("船表和 WG 对过了，新增 {added} 条"),
                Err(e) => eprintln!("船表更新失败: {e:#}"),
            }
        });
    }
    if let Some(l) = &learner {
        l.kick();
    }
    let (mut seen, mut queued) = (None, None);
    let plans = Plans::load(opts.mode).map_err(|e| eprintln!("没有方案 A 模型，用原来的赛前模型: {e:#}")).ok();
    let blame = live::model::Blame::load();
    {
        let cfg = Arc::new(import::Cfg { data: data.into(), models: models.clone(), region, opts, personal, replays, plans: plans.clone(), blame: blame.clone() });
        let _ = viewing.set(cfg.clone());
        tokio::spawn(import::run(cfg, store, state.clone(), importing, kicked, Arc::new(|file: &Path| live::replay::read(file)), Arc::new(import::fill)));
    }
    let mut settle = Settle { settler: Settler::new(log_dir.clone(), game_dir.join("replays"), blame).with_due(expected).with_seen(table), current: String::new(), state: state.clone(), learner };
    loop {
        match queued.take().or_else(|| new_battle(game_dir, &mut seen)) {
            Some((file, arena)) => {
                let current = arena.date_time.clone();
                settle.current = replay_stamp(current.as_deref().unwrap_or_default());
                // A touched file or half-written replacement must not restart the same log.
                let next = || {
                    queued = new_battle(game_dir, &mut seen).filter(|(_, a)| a.date_time.is_some() && a.date_time != current);
                    queued.is_some()
                };
                if let Err(e) = one_battle::one_battle(&file, arena, region, data, opts, personal, plans.as_ref(), &state, &log_dir, &mut settle, next).await {
                    eprintln!("这一局出错: {e:#}");
                }
                eprintln!("等待下一局…");
            }
            // short, so the lineup is on screen well under a second after the game writes the arena file
            None => {
                settle.poll();
                // only between battles, where the half second it takes holds nothing up: a finished log is packed
                settle.settler.pack(&settle.current);
                tokio::time::sleep(Duration::from_millis(500)).await
            }
        }
    }
}

/// recent.jsonl, and a copy of its rows that a request reads without waiting for a sync: the HTTP loop serves one
/// connection at a time, so /battle and /live would hang behind it.
pub(crate) struct Recent {
    store: Mutex<Store>,
    rows: Mutex<Vec<Row>>,
    /// Set when the startup sync is done; until then a request that found the lock free would do that long sync itself.
    ready: AtomicBool,
    /// The store's, read while a sync holds its lock.
    progress: Arc<Progress>,
}

impl Recent {
    pub(crate) fn open(store: Store) -> Self {
        Self { rows: Mutex::new(store.rows().to_vec()), progress: store.progress(), store: Mutex::new(store), ready: AtomicBool::new(false) }
    }

    /// Takes the finished replays without a row into `store` (this one's, locked), then into the copy.
    fn sync(&self, store: &mut Store, replays: &[PathBuf], logs: &Path) {
        match store.sync(replays, logs) {
            Ok(_) => {
                let mut rows = self.rows.lock().unwrap();
                // not only new rows: old ones read once more (开局预判) change in place
                if *rows != store.rows() {
                    *rows = store.rows().to_vec();
                }
            }
            Err(e) => eprintln!("近期战绩保存失败: {e:#}"),
        }
    }

    /// `sync` now, after the one that may be running: the replay import needs every row before it looks for battles.
    pub(crate) fn sync_now(&self, replays: &[PathBuf], logs: &Path) {
        self.sync(&mut self.store.lock().unwrap(), replays, logs);
    }

    /// The rows as of the last sync or merge.
    pub(crate) fn rows(&self) -> Vec<Row> {
        self.rows.lock().unwrap().clone()
    }

    /// Gives the row of battle `id` what its log, written after it, says.
    pub(crate) fn relog(&self, id: &str, log: Log) {
        let mut store = self.store.lock().unwrap();
        match store.set_log(id, log) {
            Ok(_) => *self.rows.lock().unwrap() = store.rows().to_vec(),
            Err(e) => eprintln!("近期战绩保存失败: {e:#}"),
        }
    }

    /// A backup's rows: those of battles without one here are added, under the store's lock (a sync under way is
    /// waited for), and requests see them at once. Returns the ids added.
    pub(crate) fn merge(&self, rows: Vec<Row>) -> Result<Vec<String>> {
        let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
        let added = store.merge(rows)?;
        *self.rows.lock().unwrap() = store.rows().to_vec();
        Ok(added)
    }
}

/// The body of /recent as of `now` (`2026-12-12T04:30:00`, local time): new replays first unless a sync is already
/// running, then the summary, every random battle with its verdict, and the ships in them. Expected values and ships
/// only from disk: no download here.
fn recent(recent: &Recent, importing: &import::Status, replays: &[PathBuf], data: &Path, now: &str) -> serde_json::Value {
    let store = if recent.ready.load(Ordering::Acquire) { recent.store.try_lock().ok() } else { None };
    let syncing = store.is_none();
    if let Some(mut store) = store {
        recent.sync(&mut store, replays, &data.join("live-log"));
    }
    let rows = recent.rows();
    let expected = expected::cached(&data.join("expected.json")).unwrap_or_default();
    let summary = summary::summary(&rows, now, &expected);
    let pvp = rows.iter().filter(|r| r.mode == "pvp");
    let battles: serde_json::Map<String, serde_json::Value> = pvp.map(|r| (r.id.clone(), serde_json::json!(summary::brief(r, summary.verdicts[&r.id], &expected)))).collect();
    let catalog = ships::Catalog::load(Some(data.join("ships-extra.json")));
    let ships: serde_json::Map<String, serde_json::Value> = rows
        .iter()
        .filter(|r| catalog.tier(&r.ship).is_some())
        .map(|r| {
            let s = catalog.get(&r.ship);
            (r.ship.clone(), serde_json::json!({ "name": s.name, "tier": s.tier, "kind": s.kind, "nation": s.nation }))
        })
        .collect();
    let (p, n) = (&recent.progress, Ordering::Relaxed);
    let sync = syncing.then(|| serde_json::json!({ "done": p.done.load(n), "total": p.total.load(n) }));
    let portrait = radar_core::recent::portrait::portrait(&rows);
    serde_json::json!({ "summary": summary, "battles": battles, "ships": ships, "portrait": portrait, "now": now, "syncing": syncing, "sync": sync, "import": importing.json(p) })
}

/// This moment in the machine's local time, as recent.jsonl stamps battles: `2026-12-12T04:30:00`.
pub(crate) fn local_now() -> String {
    let [year, month, day, hour, minute, second] = local_time();
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}")
}

/// The same moment as [year, month, day, hour, minute, second].
fn local_time() -> [u16; 6] {
    let mut t = windows_sys::Win32::Foundation::SYSTEMTIME::default();
    // SAFETY: only fills the struct it is given
    unsafe { windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut t) };
    [t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond]
}

/// `history::Settler` for every battle in the log, and /live for the one on show.
pub(crate) struct Settle {
    pub(crate) settler: Settler,
    /// Id of the battle on show.
    pub(crate) current: String,
    pub(crate) state: Arc<Mutex<Served>>,
    /// `--personal`: learns from each battle once settled.
    pub(crate) learner: Option<learn::Learner>,
}

impl Settle {
    pub(crate) fn poll(&mut self) {
        let Some((id, line)) = self.settler.poll() else { return };
        eprintln!("{id}: 换成录像里的结算伤害");
        if let Some(l) = &self.learner {
            l.kick();
        }
        if id == self.current {
            self.state.lock().unwrap().live.push(line);
        }
    }
}

/// The battle the game has started since `seen`, the last one returned here: its arena file and
/// what it says. The game writes a new tempArenaInfo.json for every battle and removes it afterwards.
fn new_battle(game_dir: &Path, seen: &mut Option<SystemTime>) -> Option<(PathBuf, arena::Arena)> {
    let (file, time) = game::latest_arena(game_dir).filter(|(_, time)| *seen != Some(*time))?;
    // half written, or held by another program: `seen` stays as it is, so the next look tries again
    let arena = arena::read_arena(&file).inspect_err(|e| eprintln!("对局文件还读不了: {e:#}")).ok()?;
    *seen = Some(time);
    Some((file, arena))
}

/// "10.12.2026 06:47:16" -> "20261210_064716", the prefix of the replay the game will save for this battle.
pub(crate) fn replay_stamp(date_time: &str) -> String {
    let d: Vec<&str> = date_time.split(['.', ' ', ':']).collect();
    match d.as_slice() {
        [day, month, year, h, m, s] => format!("{year}{month}{day}_{h}{m}{s}"),
        _ => date_time.replace([' ', ':', '.'], "_"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn a_battle_whose_file_could_not_be_read_at_first_is_not_missed() {
        let game = std::env::temp_dir().join(format!("potato-radar-arena-{}", std::process::id()));
        std::fs::create_dir_all(game.join("replays")).unwrap();
        // the same modification time before and after: nothing but trying again can find it
        let (file, time) = (game.join("replays").join("tempArenaInfo.json"), SystemTime::now());
        let write = |text: &str| {
            std::fs::write(&file, text).unwrap();
            std::fs::File::options().write(true).open(&file).unwrap().set_modified(time).unwrap();
        };
        let json = r#"{"vehicles":[{"id":1000,"name":"a","relation":0,"shipId":4279154384}],"matchGroup":"pvp"}"#;
        let mut seen = None;
        write(&json[..40]); // the game is still writing
        let early = new_battle(&game, &mut seen).is_some();
        write(json);
        let found = new_battle(&game, &mut seen).map(|(_, arena)| arena.vehicles.len());
        let again = new_battle(&game, &mut seen).is_some();
        std::fs::remove_dir_all(&game).unwrap();
        assert_eq!((early, found, again), (false, Some(1), false));
    }

    /// /recent over a temp data folder holding `files`, after the startup sync, with the store's lock held or not.
    fn recent_in(name: &str, files: &[(&str, String)], held: bool) -> serde_json::Value {
        let data = std::env::temp_dir().join(format!("potato-radar-recent-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        for (file, text) in files {
            std::fs::write(data.join(file), text).unwrap();
        }
        let store = Recent::open(Store::open(data.join("recent.jsonl")));
        store.ready.store(true, Ordering::Release);
        let _lock = held.then(|| store.store.lock().unwrap());
        if held {
            // as a sync that has opened 3 of 85 replays leaves it
            store.progress.done.store(3, Ordering::Relaxed);
            store.progress.total.store(85, Ordering::Relaxed);
        }
        let body = recent(&store, &import::Status::default(), &[data.join("no-replays")], &data, "2026-12-12T04:30:00");
        std::fs::remove_dir_all(&data).unwrap();
        body
    }

    fn fixture_rows() -> (String, String) {
        let fixture: serde_json::Value = serde_json::from_str(include_str!("../../radar-core/tests/fixtures/recent_rows.json")).unwrap();
        (fixture["rows"].as_array().unwrap().iter().map(|r| format!("{r}\n")).collect(), fixture["expected"].to_string())
    }

    #[test]
    fn recent_does_not_wait_for_a_running_sync() {
        let (rows, expected) = fixture_rows();
        let start = Instant::now();
        // the lock is held for the whole call: waiting for it would never return
        let got = recent_in("held", &[("recent.jsonl", rows), ("expected.json", expected)], true);
        assert!(start.elapsed() < Duration::from_secs(5));
        assert_eq!((got["syncing"].as_bool(), got["battles"].as_object().unwrap().len()), (Some(true), 67));
        let (done, total) = (got["sync"]["done"].as_u64().unwrap(), got["sync"]["total"].as_u64().unwrap());
        assert!(done <= total);
        assert_eq!((done, total), (3, 85));
    }

    #[test]
    fn recent_adds_up_the_stored_rows() {
        fn close(a: &serde_json::Value, b: &serde_json::Value) -> bool {
            use serde_json::Value;
            match (a, b) {
                (Value::Number(x), Value::Number(y)) => (x.as_f64().unwrap() - y.as_f64().unwrap()).abs() <= 1e-9 * x.as_f64().unwrap().abs().max(1.0),
                (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(x, y)| close(x, y)),
                (Value::Object(x), Value::Object(y)) => x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| close(v, w))),
                _ => a == b,
            }
        }
        let want: serde_json::Value = serde_json::from_str(include_str!("../../radar-core/tests/fixtures/recent_summary.json")).unwrap();
        let (rows, expected) = fixture_rows();
        let got = recent_in("rows", &[("recent.jsonl", rows), ("expected.json", expected)], false);
        assert_eq!(got["syncing"], false);
        assert!(got["sync"].is_null() && got["import"].is_null());
        assert!(close(&got["summary"]["periods"], &want["periods"]), "periods differ");
        assert!(close(&got["summary"]["days"], &want["days"]), "days differ");
        let battles = got["battles"].as_object().unwrap();
        assert_eq!(battles.len(), 67);
        assert!(battles.values().all(|b| b["v"].is_string() && b["damage"].is_number()));
        let ships = got["ships"].as_object().unwrap();
        let catalog = ships::Catalog::load(None);
        assert!(!ships.is_empty() && ships.iter().all(|(id, s)| catalog.tier(id).is_some() && s["name"].is_string()));
        assert_eq!(got["now"], "2026-12-12T04:30:00");
    }

    #[test]
    fn recent_without_rows_is_empty() {
        let got = recent_in("empty", &[], false);
        assert_eq!(got["battles"], serde_json::json!({}));
        assert_eq!(got["ships"], serde_json::json!({}));
        assert_eq!(got["summary"]["days"], serde_json::json!({}));
        assert!(got["summary"]["periods"]["7d"].is_null());
    }

    #[test]
    fn local_now_is_a_stamp() {
        let now = local_now();
        assert_eq!((now.len(), &now[4..5], &now[10..11]), (19, "-", "T"), "{now}");
    }
}
