//! `radar-cli serve`: waits for each battle the game starts, serves it over HTTP, and keeps the history and the
//! recent battles beside it.
use crate::backup::Backup;
use crate::feed::Plans;
use crate::{http, import, learn, models_dir, one_battle};
use anyhow::{Context, Result};
use radar_core::history::{self, Settler};
use radar_core::recent::store::{self, Progress, Store};
use radar_core::recent::{summary, Log, Row};
use radar_core::{arena, expected, fetch, game, live, relay, seen, ships, upload};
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
    /// The server of the battle on show, for POST /recent7.
    pub(crate) region: Option<game::Region>,
}

/// POST /recent7's answer for one account: `{"recent": …}` (null: no battles in seven days), or `{"error": …}`. The
fn seven_days(file: &Path, region: game::Region, id: &str, cached: Option<&relay::Relay>, expected: &Path) -> String {
    let ask = || {
        tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(async {
            if let (Some(r), Ok(n)) = (cached, id.parse::<u64>()) {
                let table = radar_core::expected::cached(expected).ok();
                if let Some(week) = r.recent(region, n).await.and_then(|x| relay::week(&x, table.as_ref())) {
                    return Ok(week);
                }
            }
            fetch::seven_days(region, id).await
        })
    };
    match radar_core::cache::seven_days(file, region, id, ask) {
        Ok(recent) => serde_json::json!({ "recent": recent }),
        Err(e) => serde_json::json!({ "error": format!("{e:#}") }),
    }
    .to_string()
}

/// POST /layout.json from the layout page: a JSON object goes to `layout.json` in `dir` whole (written aside, then put
/// in place, so the window never reads half of it); `{"ok": true}` or `{"error": …}`.
fn save_layout(dir: &Path, text: &str) -> String {
    if !serde_json::from_str::<serde_json::Value>(text).is_ok_and(|v| v.is_object()) {
        return serde_json::json!({ "error": "不是布局" }).to_string();
    }
    let (aside, file) = (dir.join("layout.json.part"), dir.join("layout.json"));
    match std::fs::create_dir_all(dir).and_then(|()| std::fs::write(&aside, text)).and_then(|()| std::fs::rename(&aside, &file)) {
        Ok(()) => serde_json::json!({ "ok": true }).to_string(),
        Err(e) => serde_json::json!({ "error": e.to_string() }).to_string(),
    }
}

/// Resolves the region for the next battle: `--region` forces it, otherwise re-detects from `game_dir`.
pub(crate) fn resolve_region(game_dir: &Path, forced: Option<game::Region>, fallback: game::Region) -> game::Region {
    if let Some(r) = forced {
        return r;
    }
    match game::detect_region(game_dir) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("重认区服失败，沿用 {:?}: {e:#}", fallback);
            fallback
        }
    }
}

fn split_account_query(path: &str) -> (&str, Option<i64>) {
    let Some((base, query)) = path.split_once('?') else { return (path, None) };
    let account = query.split('&').find_map(|kv| kv.strip_prefix("account=")?.parse::<i64>().ok());
    (base, account)
}

pub(crate) async fn serve(game_dir: &Path, forced_region: Option<game::Region>, data: &Path, opts: fetch::Options, port: u16, personal: bool, use_relay: bool, beat: Option<String>, uploads: Vec<String>) -> Result<()> {
    let mut region = match forced_region {
        Some(r) => r,
        None => game::detect_region(game_dir)?,
    };
    // seven-day stats are asked for one player at a time, when the user opens his row (POST /recent7), never for a roster
    let opts = fetch::Options { yuyuko: false, ..opts };
    let state = Arc::new(Mutex::new(Served::default()));
    // the shared stats cache (it asks for Asia only)
    let relay = use_relay.then(|| relay::Relay::new(data).map_err(|e| eprintln!("共享缓存不可用: {e:#}")).ok()).flatten().map(Arc::new);
    let listener = TcpListener::bind(("127.0.0.1", port)).with_context(|| format!("端口 {port} 用不了"))?;
    let (log_dir, models, expected) = (data.join("live-log"), models_dir(data), data.join("expected.json"));
    std::fs::create_dir_all(&log_dir)?;
    // a new install reads the battles played from now on; the older replays wait for 导入录像
    if let Err(e) = store::start_unread(data, &local_now().replace(['-', ':'], "").replace('T', "_")) {
        eprintln!("记不下从哪一局开始读: {e:#}");
    }
    // one table for both who add to it: the sync of finished replays and the settling of the battle just played
    let table = Arc::new(seen::Table::open(data.join(seen::FILE)));
    let store = Arc::new(Recent::open(Store::open(data.join("recent.jsonl")).with_seen(table.clone())));
    // 「导入录像」: the clicks, and how far the import is
    let (kick, kicked) = tokio::sync::mpsc::unbounded_channel();
    let importing = Arc::new(import::Status::default());
    let replays = vec![game_dir.join("replays"), data.join("model").join("replays")];
    // the personal correction learns from the replays already in the game folder now, and from each battle once it is settled
    let learner = personal.then(|| learn::Learner::new(game_dir, data, models.clone()));
    // what an import works with, for 录像回放 as well: set once the models are loaded
    let viewing: Arc<std::sync::OnceLock<Arc<import::Cfg>>> = Arc::default();
    {
        let (state, store, importing, clicked) = (state.clone(), store.clone(), importing.clone(), importing.clone());
        // finished replays: the game's own folder, and the model archive that outlives the game's 30-replay cap
        let (logs, replays, results) = (log_dir.clone(), replays.clone(), data.join("history-results.json"));
        let expected = expected.clone();
        // the first sync reads every replay (seconds): on its own thread, requests meanwhile get the rows already on disk
        {
            let (store, replays, logs, table) = (store.clone(), replays.clone(), logs.clone(), table.clone());
            std::thread::spawn(move || {
                // once: what an older version kept by the header alone, before the sync reads the stats from it
                history::recheck_modes(&logs, &replays, &table);
                store.sync(&mut store.store.lock().unwrap(), &replays, &logs);
                store.ready.store(true, Ordering::Release);
            });
        }
        let (unread, learns) = (data.join(store::UNREAD_BEFORE), learner.clone());
        let data = data.to_path_buf();
        // /history keeps the results it finds in a file that an imported backup adds to as well: one at a time
        let listing = Arc::new(Mutex::new(()));
        let backup = Arc::new(Backup::new(data.clone(), store.clone(), listing.clone(), learner.clone()));
        let viewing = viewing.clone();
        let (served, seven_file, cached, table_file, layout) = (state.clone(), data.join("recent7.json"), relay.clone(), data.join("expected.json"), data.clone());
        let long = move |path: &str, body: &str| -> Option<http::Job> {
            let import = match path {
                // the body is the account id; the server is the battle's, or else the one its id belongs to
                "/recent7" => {
                    let (file, id, cached, expected) = (seven_file.clone(), body.trim().to_string(), cached.clone(), table_file.clone());
                    let region = served.lock().unwrap().region.or_else(|| game::Region::from_account(id.parse().ok()?))?;
                    return Some(Box::new(move || seven_days(&file, region, &id, cached.as_deref(), &expected)));
                }
                // the layout page's save: any JSON object, the window reads what it knows of it
                http::LAYOUT => {
                    let (dir, text) = (layout.clone(), body.to_string());
                    return Some(Box::new(move || save_layout(&dir, &text)));
                }
                "/backup/export" => false,
                "/backup/import" => true,
                // 录像回放 (实验): the body is the replay's path
                "/replay-view" => {
                    let (cfg, file, relay) = (viewing.clone(), PathBuf::from(body), cached.clone());
                    return Some(Box::new(move || import::view(cfg.get(), relay.as_deref(), &file)));
                }
                _ => return None,
            };
            let (backup, zip) = (backup.clone(), PathBuf::from(body));
            Some(Box::new(move || backup.run(import, &zip, local_time())))
        };
        // read from disk on every call: the past battles with their results, or one battle's win-rate curve or players
        let history = move |path: &str| {
            let (base, account) = split_account_query(path);
            if base == http::LAYOUT {
                return std::fs::read_to_string(data.join("layout.json")).ok();
            }
            if base == "/recent" {
                return Some(recent(&store, &importing, &replays, &data, &local_now(), account).to_string());
            }
            match base.strip_prefix("/history")? {
                "" => {
                    let _held = listing.lock().unwrap_or_else(|e| e.into_inner());
                    let mut items = history::list(&logs, &replays, &results);
                    if let Some(sel) = account {
                        let default_id = store
                            .rows()
                            .iter()
                            .filter_map(|r| Some((r.id.as_str(), r.account?)))
                            .max_by(|a, b| a.0.cmp(b.0))
                            .map(|(_, a)| a)
                            .or_else(|| items.iter().filter_map(|i| i["account"].as_i64()).next());
                        items.retain(|item| item["account"].as_i64() == Some(sel) || (item["account"].is_null() && Some(sel) == default_id));
                    }
                    Some(serde_json::Value::Array(items).to_string())
                }
                one => match one.strip_prefix('/')?.split_once('/')? {
                    (id, "curve") => Some(serde_json::json!(history::curve(&logs, id)?).to_string()),
                    (id, "players") => Some(match live::due::Ctx::load(&expected) {
                        Some(ctx) => history::players_judged(&logs, id, &ctx, &results),
                        None => history::players(&logs, id),
                    }?.to_string()),
                    (id, "swings") => Some(serde_json::json!(history::swings(&logs, id)?).to_string()),
                    (id, "review") => {
                        let ctx = live::due::Ctx::load(&expected);
                        let mut rows = store.rows();
                        if let Some(acc) = history::battle_account(&logs, id) {
                            let default_id = rows.iter().filter_map(|r| Some((r.id.as_str(), r.account?))).max_by(|a, b| a.0.cmp(b.0)).map(|(_, a)| a);
                            rows.retain(|r| r.account == Some(acc) || (r.account.is_none() && Some(acc) == default_id));
                        }
                        Some(serde_json::json!(history::review(&logs, id, &replays, &results, &rows, ctx.as_ref())?).to_string())
                    }
                    _ => None,
                },
            }
        };
        let import = move || {
            // the older replays too, from now on: the import's sync and the personal correction read them
            if let Err(e) = std::fs::remove_file(&unread).map(|_| eprintln!("导入录像：以后旧录像也读")) {
                if e.kind() != std::io::ErrorKind::NotFound {
                    eprintln!("删不掉 {}: {e:#}", unread.display());
                }
            }
            if let Some(l) = &learns {
                l.kick();
            }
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
    // The expected values for PR: the release's zip carries a whole table beside the exe, taken into the data folder
    // here (the user, 2026-12-16: "由新程序自己放入appdata里面去"); then today's, as the encyclopedia and ShipTool.
    // Until now only a battle fetched them, and the recent page went unscored for whoever had only imported replays.
    let expected_file = data.join("expected.json");
    if let Some(beside) = std::env::current_exe().ok().map(|e| e.with_file_name("expected.json")).filter(|p| p.exists()) {
        match expected::adopt(&beside, &expected_file) {
            Ok(taken) => eprintln!("随程序带的期望值表{}", if taken { "放进了数据目录" } else { "不比已有的新，没用" }),
            Err(e) => eprintln!("随程序带的期望值表读不了: {e:#}"),
        }
    }
    {
        let (file, table, wg) = (data.join("ships-extra.json"), radar_core::shiptool::file(data), fetch::Clients::new()?.wg);
        let http = wg.clone();
        tokio::spawn(async move {
            if let Err(e) = expected::load(&http, &expected_file).await {
                eprintln!("{e:#}");
            }
        });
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
    // registered now so the first battle's lookup does not wait for it
    if let Some(r) = relay.clone().filter(|_| region == game::Region::Asia) {
        tokio::spawn(async move { r.warm().await });
    }
    // the online count, at start and hourly while 匿名统计 is on; the region only with the shared cache's switch too
    let beats = beat.and_then(|version| Some((relay.clone().or_else(|| relay::Relay::new(data).map(Arc::new).map_err(|e| eprintln!("在线统计不可用: {e:#}")).ok())?, version)));
    if let Some((r, version)) = beats {
        // shortcut: the region found at start; a game moved to another server is counted on the old one until a restart
        let region = use_relay.then_some(region);
        tokio::spawn(async move {
            let mut every = tokio::time::interval(Duration::from_secs(3600));
            loop {
                every.tick().await;
                let _ = r.beat(region, &version).await;
            }
        });
    }
    let mut last_task = std::time::Instant::now();
    let mut uploader = relay.as_ref().filter(|_| !uploads.is_empty()).map(|_| upload::Uploader::new(data, &log_dir, uploads.clone()));
    // the battle being made again from its replay for the server, one at a time
    let mut again: Option<tokio::task::JoinHandle<()>> = None;
    let plans = Plans::load(opts.mode).map_err(|e| eprintln!("没有方案 A 模型，用原来的赛前模型: {e:#}")).ok();
    let blame = live::model::Blame::load();
    {
        let cfg = Arc::new(import::Cfg { data: data.into(), models: models.clone(), region, opts, personal, replays, plans, blame });
        let _ = viewing.set(cfg.clone());
        // the personal correction's battles without seats get their players looked up: stats alone, whatever 设置 has on
        if let Some(l) = &learner {
            let lookups = import::Cfg { data: data.into(), models: models.clone(), region, opts: fetch::Options { mode: radar_core::plan_a::Mode::NoApi, ..Default::default() }, personal: false, replays: vec![game_dir.join("replays")], plans: None, blame: None };
            tokio::spawn(import::seats_for_learning(Arc::new(lookups), store.clone(), state.clone(), importing.clone(), l.clone()));
        }
        tokio::spawn(import::run(cfg, store, state.clone(), importing, kicked, Arc::new(|file: &Path| live::replay::read(file)), Arc::new(import::fill), learner.clone()));
    }
    let mut settle = Settle { settler: Settler::new(log_dir.clone(), game_dir.join("replays"), blame).with_due(expected).with_defs(models.join("defs")).with_seen(table), current: String::new(), state: state.clone(), learner };
    loop {
        match queued.take().or_else(|| new_battle(game_dir, &mut seen)) {
            Some((file, arena)) => {
                region = resolve_region(game_dir, forced_region, region);
                let current = arena.date_time.clone();
                settle.current = replay_stamp(current.as_deref().unwrap_or_default());
                // A touched file or half-written replacement must not restart the same log.
                let next = || {
                    queued = new_battle(game_dir, &mut seen).filter(|(_, a)| a.date_time.is_some() && a.date_time != current);
                    queued.is_some()
                };
                if let Err(e) = one_battle::one_battle(&file, arena, region, data, opts, personal, plans.as_ref(), relay.as_ref(), &uploads, &state, &log_dir, &mut settle, next).await {
                    eprintln!("这一局出错: {e:#}");
                }
                eprintln!("等待下一局…");
            }
            // short, so the lineup is on screen well under a second after the game writes the arena file
            None => {
                settle.poll();
                // only between battles, where the half second it takes holds nothing up: a finished log is packed
                settle.settler.pack(&settle.current);
                if let Some(r) = relay.as_ref().filter(|r| r.has_task() && last_task.elapsed() >= Duration::from_secs(relay::TASK_GAP)) {
                    last_task = std::time::Instant::now();
                    let r = r.clone();
                    tokio::spawn(async move { r.work().await });
                }
                if let (Some(u), Some(r)) = (uploader.as_mut(), relay.as_ref()) {
                    u.tick(r, &settle.current);
                    // made on a task of its own: lookups and a replay run take seconds, and a battle may start meanwhile
                    if let Some(w) = again.as_ref().is_none_or(|j| j.is_finished()).then(|| u.take_wanted()).flatten() {
                        let (cfg, r) = (viewing.get().cloned(), r.clone());
                        again = Some(tokio::spawn(async move {
                            let pack = match cfg {
                                Some(cfg) => import::again(&cfg, &w.id).await,
                                None => None,
                            };
                            upload::send_again(&r, w, pack).await;
                        }));
                    }
                }
                tokio::time::sleep(Duration::from_millis(500)).await
            }
        }
    }
}

/// `recent.jsonl`, and a copy of its rows that a request reads without waiting for a sync: the HTTP loop serves one
/// connection at a time, so /battle and /live would hang behind it.
pub(crate) struct Recent {
    store: Mutex<Store>,
    rows: Mutex<Vec<Row>>,
    seen: Option<Arc<seen::Table>>,
    /// Set when the startup sync is done; until then a request that found the lock free would do that long sync itself.
    ready: AtomicBool,
    /// The store's, read while a sync holds its lock.
    progress: Arc<Progress>,
}

impl Recent {
    pub(crate) fn open(store: Store) -> Self {
        let seen = store.seen_table();
        Self { rows: Mutex::new(store.rows().to_vec()), progress: store.progress(), store: Mutex::new(store), seen, ready: AtomicBool::new(false) }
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
/// only from disk: no download here. When `rows` span multiple accounts, `account` selects one (defaulting to the
/// account of the most recent battle).
fn recent(recent: &Recent, importing: &import::Status, replays: &[PathBuf], data: &Path, now: &str, account: Option<i64>) -> serde_json::Value {
    let store = if recent.ready.load(Ordering::Acquire) { recent.store.try_lock().ok() } else { None };
    let syncing = store.is_none();
    if let Some(mut store) = store {
        recent.sync(&mut store, replays, &data.join("live-log"));
    }
    let all_rows: Vec<Row> = recent
        .rows()
        .into_iter()
        .filter(|r| !(r.mode == "pvp" && recent.seen.as_ref().is_some_and(|s| s.has_bots(&r.id))))
        .collect();
    // Collect distinct accounts, ordered newest battle first so accounts[0] is the default.
    let mut by_acc: std::collections::HashMap<i64, (String, Option<game::Region>, String)> = std::collections::HashMap::new();
    for r in &all_rows {
        let Some(id) = r.account else { continue };
        let name = r.name.as_deref().unwrap_or("");
        let reg = r.region.or_else(|| game::Region::from_account(id));
        match by_acc.get_mut(&id) {
            Some((last_id, prev_reg, prev_name)) => {
                if r.id > *last_id {
                    last_id.clone_from(&r.id);
                    if reg.is_some() {
                        *prev_reg = reg;
                    }
                    if !name.is_empty() {
                        *prev_name = name.to_string();
                    }
                } else if prev_name.is_empty() && !name.is_empty() {
                    *prev_name = name.to_string();
                }
            }
            None => {
                by_acc.insert(id, (r.id.clone(), reg, name.to_string()));
            }
        }
    }
    let mut accounts: Vec<(i64, String, Option<game::Region>, String)> = by_acc.into_iter().map(|(id, (last, reg, name))| (id, last, reg, name)).collect();
    accounts.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let default_id = accounts.first().map(|a| a.0);
    let selected = account.filter(|id| accounts.iter().any(|a| a.0 == *id)).or(default_id);
    let rows: Vec<Row> = match selected {
        Some(sel) => all_rows.into_iter().filter(|r| r.account == Some(sel) || (r.account.is_none() && Some(sel) == default_id)).collect(),
        None => all_rows,
    };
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
    let accounts_json: Vec<serde_json::Value> = accounts
        .iter()
        .map(|(id, _, reg, name)| {
            let label = if name.is_empty() { id.to_string() } else { name.clone() };
            serde_json::json!({ "id": id, "region": reg, "name": label })
        })
        .collect();
    serde_json::json!({ "summary": summary, "battles": battles, "ships": ships, "portrait": portrait, "accounts": accounts_json, "account": selected, "now": now, "syncing": syncing, "sync": sync, "import": importing.json(p), "import_last": importing.last_json(), "unread_before": store::unread_before(data) })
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
        let body = recent(&store, &import::Status::default(), &[data.join("no-replays")], &data, "2026-12-12T04:30:00", None);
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

    #[test]
    fn resolve_region_follows_preferences_unless_forced() {
        let game = std::env::temp_dir().join(format!("potato-radar-region-switch-{}", std::process::id()));
        std::fs::create_dir_all(&game).unwrap();
        std::fs::write(game.join("preferences.xml"), "<active_server>WOWS ASIA</active_server>").unwrap();
        assert_eq!(resolve_region(&game, None, game::Region::Ru), game::Region::Asia);
        std::fs::write(game.join("preferences.xml"), "<active_server>WOWS EU</active_server>").unwrap();
        assert_eq!(resolve_region(&game, None, game::Region::Asia), game::Region::Eu);
        assert_eq!(resolve_region(&game, Some(game::Region::Na), game::Region::Eu), game::Region::Na);
        std::fs::remove_dir_all(&game).unwrap();
    }

    #[test]
    fn recent_separates_accounts_and_defaults_to_latest() {
        let data = std::env::temp_dir().join(format!("potato-radar-multi-acct-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        let (rows_text, expected) = fixture_rows();
        let mut rows: Vec<Row> = rows_text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        // First 2 rows -> EU (676290577, older), rest -> ASIA (2031646775, newer)
        for (i, r) in rows.iter_mut().enumerate() {
            if i < 2 {
                (r.account, r.region, r.name) = (Some(676_290_577), Some(game::Region::Eu), Some("gabaleuro".into()));
            } else {
                (r.account, r.region, r.name) = (Some(2_031_646_775), Some(game::Region::Asia), Some("gabale".into()));
            }
        }
        let text: String = rows.iter().map(|r| format!("{}\n", serde_json::to_string(r).unwrap())).collect();
        std::fs::write(data.join("recent.jsonl"), text).unwrap();
        std::fs::write(data.join("expected.json"), expected).unwrap();
        let store = Recent::open(Store::open(data.join("recent.jsonl")));
        store.ready.store(true, Ordering::Release);

        let default_ans = recent(&store, &import::Status::default(), &[], &data, "2026-12-12T04:30:00", None);
        assert_eq!(default_ans["account"], 2_031_646_775);
        assert_eq!(default_ans["accounts"].as_array().unwrap().len(), 2);
        assert_eq!(default_ans["accounts"][0]["id"], 2_031_646_775);
        assert_eq!(default_ans["accounts"][1]["id"], 676_290_577);
        assert_eq!(default_ans["battles"].as_object().unwrap().len(), 65);

        let eu_ans = recent(&store, &import::Status::default(), &[], &data, "2026-12-12T04:30:00", Some(676_290_577));
        assert_eq!(eu_ans["account"], 676_290_577);
        assert_eq!(eu_ans["battles"].as_object().unwrap().len(), 2);
        assert_eq!(split_account_query("/recent?account=676290577"), ("/recent", Some(676_290_577)));
        std::fs::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn recent_filters_out_bot_filled_random_battles_known_in_seen() {
        let data = std::env::temp_dir().join(format!("potato-radar-recent-bots-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        let (rows_text, expected) = fixture_rows();
        let mut lines: Vec<&str> = rows_text.lines().collect();
        let bot_row: Row = serde_json::from_str(lines[0]).unwrap();
        lines.truncate(3);
        std::fs::write(data.join("recent.jsonl"), lines.join("\n") + "\n").unwrap();
        std::fs::write(data.join("expected.json"), expected).unwrap();
        // Mark the first row's id as having a bot seat in seen.jsonl
        std::fs::write(
            data.join(seen::FILE),
            format!("{{\"id\":\"{}\",\"win\":true,\"p\":[[-1000001,1,1,100,1000,1,600],[2007854337,1,1,200,2000,1,600]]}}\n", bot_row.id),
        )
        .unwrap();
        let table = Arc::new(seen::Table::open(data.join(seen::FILE)));
        let store = Recent::open(Store::open(data.join("recent.jsonl")).with_seen(table));
        store.ready.store(true, Ordering::Release);
        let ans = recent(&store, &import::Status::default(), &[], &data, "2026-12-12T04:30:00", None);
        assert_eq!(ans["battles"].as_object().unwrap().len(), 2);
        assert!(!ans["battles"].as_object().unwrap().contains_key(&bot_row.id));
        std::fs::remove_dir_all(&data).unwrap();
    }
}
