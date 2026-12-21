//! `radar-cli serve`: waits for each battle the game starts, serves it over HTTP, and keeps the history and the
//! recent battles beside it.
use crate::backup::Backup;
use crate::feed::Plans;
use crate::{http, import, learn, models_dir, one_battle, refresh};
use anyhow::{Context, Result};
use radar_core::history::{self, Settler};
use radar_core::recent::store::{self, Progress, Store};
use radar_core::recent::{summary, Log, Row};
use radar_core::{arena, expected, fetch, game, live, relay, seen, ships, upload};
use std::collections::HashMap;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

#[derive(Default)]
pub(crate) struct Served {
    /// Increments each time a new battle replaces the served state.
    pub(crate) generation: u64,
    pub(crate) battle: Option<String>,
    /// Every live line of the current battle, oldest first.
    pub(crate) live: Vec<String>,
    /// What `live::swings` reads of those lines.
    pub(crate) frames: Vec<live::swings::Frame>,
    /// Bumps whenever `frames` changes in place; paired with `(generation, frames.len())` to cache serialized swings.
    pub(crate) frames_gen: u64,
    /// Cached JSON array for `live::swings::swings(&frames)`.
    pub(crate) swings_cache: Option<((u64, u64, usize), Arc<str>)>,
    /// Set by POST /refresh until `one_battle` has seen it.
    pub(crate) refresh: bool,
    /// The battle on show is still looking players up and writing them to the cache: the replay import waits.
    pub(crate) fetching: bool,
    /// The server of the battle on show, for POST /recent7.
    pub(crate) region: Option<game::Region>,
    /// A guessed realm for which the opening roster never supplied enough voters.
    pub(crate) pending_vote: bool,
    /// Display-only J04 + D19 state, isolated from `live`, `frames`, and battle logs.
    pub(crate) joint: crate::joint::JointDisplay,
}

/// POST /recent7's answer for one account: `{"recent": …, "ship_modes": …}`, or `{"error": …}`.
/// Accepts either plain `"<id>"` or JSON `{"id": "...", "ship_id": "...", "yuyuko": true}`.
/// Shared cache first; Yuyuko where it has no week of the account, its answer handed back to the cache when it asks
fn seven_days(
    file: &Path,
    region: game::Region,
    body: &str,
    cached: Option<Arc<relay::Relay>>,
    expected: &Path,
    vortex: &Arc<radar_core::api::Http>,
    rt: &tokio::runtime::Handle,
) -> String {
    let trimmed = body.trim();
    let (id, ship_id, want_yuyuko) = if trimmed.starts_with('{') {
        let v: serde_json::Value = serde_json::from_str(trimmed).unwrap_or_default();
        let id = v["id"].as_str().unwrap_or_default().trim().to_string();
        let ship_id = v["ship_id"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
        let want_yuyuko = v["yuyuko"].as_bool().unwrap_or(true);
        (id, ship_id, want_yuyuko)
    } else {
        (trimmed.to_string(), None, true)
    };
    let modes_file = file.with_file_name("ship_modes.json");
    let fetch_modes = || async {
        let sid = ship_id.as_deref()?;
        let (modes_file, id_owned, sid_owned, vortex_http, rt_inner) = (modes_file.clone(), id.clone(), sid.to_string(), vortex.clone(), rt.clone());
        tokio::time::timeout(
            Duration::from_secs(12),
            tokio::task::spawn_blocking(move || {
                radar_core::cache::ship_modes(&modes_file, region, &id_owned, &sid_owned, || {
                    rt_inner.block_on(fetch::ship_modes_with(&vortex_http, region, &id_owned, &sid_owned))
                })
                .ok()
            }),
        )
        .await
        .ok()
        .and_then(|r| r.ok())
        .flatten()
    };
    if !want_yuyuko {
        let ship_modes = rt.block_on(fetch_modes());
        return serde_json::json!({ "ship_modes": ship_modes }).to_string();
    }
    let fetch_recent = || {
        let (file, id, cached, expected, rt_inner) = (file.to_path_buf(), id.clone(), cached.clone(), expected.to_path_buf(), rt.clone());
        async move {
            tokio::task::spawn_blocking(move || {
                radar_core::cache::seven_days(&file, region, &id, || {
                    rt_inner.block_on(async {
                        let mut back = None;
                        let mut fallback = None;
                        if let (Some(r), Ok(n)) = (cached, id.parse::<u64>()) {
                            let table = radar_core::expected::cached(&expected).ok();
                            // the user waits on this: a slow cache is passed over for Yuyuko
                            let heard = r.recent_within(region, n, Duration::from_secs(3)).await.unwrap_or_default();
                            let relay_recent = heard.recent.as_ref().and_then(|x| relay::week(x, table.as_ref()));
                            if heard.ticket.is_none() {
                                if let Some(week) = relay_recent {
                                    return Ok(week);
                                }
                            }
                            if heard.empty {
                                return Ok(relay_recent.flatten());
                            }
                            fallback = relay_recent.flatten();
                            back = heard.ticket.map(|t| (r, n, t));
                        }
                        match fetch::seven_days(region, &id).await {
                            Ok((mut recent, answer)) => {
                                if let Some((r, n, t)) = back {
                                    // handed back on the serve runtime: the user does not wait and pooled H2 connections stay alive
                                    rt_inner.spawn(async move {
                                        let _ = tokio::time::timeout(Duration::from_secs(20), r.upload_yuyuko(&t, n, &answer)).await;
                                    });
                                }
                                if let (Some(ref mut r), Some(fb)) = (&mut recent, &fallback) {
                                    r.month = r.month.take().or_else(|| fb.month.clone());
                                    if r.ships.is_empty() && !fb.ships.is_empty() {
                                        r.ships = fb.ships.clone();
                                    }
                                    if let (Some(rw), Some(fw)) = (&mut r.week, &fb.week) {
                                        if rw.club.is_none() {
                                            rw.club = fw.club.clone();
                                        }
                                        if rw.div2.is_none() {
                                            rw.div2 = fw.div2.clone();
                                        }
                                        if rw.div3.is_none() {
                                            rw.div3 = fw.div3.clone();
                                        }
                                    }
                                }
                                Ok(recent.or(fallback))
                            }
                            Err(_) if fallback.is_some() => Ok(fallback),
                            Err(e) => Err(e),
                        }
                    })
                })
            })
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?
        }
    };
    let (recent_res, ship_modes) = rt.block_on(async { tokio::join!(fetch_recent(), fetch_modes()) });
    match recent_res {
        Ok(recent) => serde_json::json!({ "recent": recent, "ship_modes": ship_modes }),
        Err(e) => serde_json::json!({ "error": format!("{e:#}"), "ship_modes": ship_modes }),
    }
    .to_string()
}

/// POST /layout.json from the layout page: a JSON object goes to `layout.json` in `dir` whole (written aside, then put
/// in place, so the window never reads half of it); `{"ok": true}` or `{"error": …}`.
fn save_layout(dir: &Path, text: &str) -> String {
    if !serde_json::from_str::<serde_json::Value>(text).is_ok_and(|v| v.is_object()) {
        return serde_json::json!({ "error": "不是布局" }).to_string();
    }
    let file = dir.join("layout.json");
    match std::fs::create_dir_all(dir).and_then(|()| radar_core::cache::replace(&file, text)) {
        Ok(()) => serde_json::json!({ "ok": true }).to_string(),
        Err(e) => serde_json::json!({ "error": e.to_string() }).to_string(),
    }
}

#[derive(Clone)]
struct FeedbackCtx {
    data: PathBuf,
    game_dir: PathBuf,
    logs: PathBuf,
    replays: Vec<PathBuf>,
    results: PathBuf,
    /// The entity definitions `history::list` reads replays with.
    defs: PathBuf,
    listing: Arc<Mutex<()>>,
    served: Arc<Mutex<Served>>,
    store: Arc<Recent>,
    relay: Arc<Mutex<Option<Arc<relay::Relay>>>>,
    runtime: Option<tokio::runtime::Handle>,
    lock: Arc<Mutex<()>>,
    app_version: Option<String>,
}

fn fb_err(msg: &str, kind: &str, remaining: usize) -> String {
    serde_json::json!({ "error": msg, "kind": kind, "remaining": remaining }).to_string()
}

fn ui_langs_from_disk(data: &Path) -> (Option<String>, Option<String>) {
    let Ok(bytes) = std::fs::read(data.join("ui.json")) else { return (None, None) };
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(&bytes) else { return (None, None) };
    let prefs = &v["prefs"];
    let ui_lang = match prefs["lang"].as_str() {
        Some("Zh") => Some("zh".into()),
        Some("En") => Some("en".into()),
        Some("Ja") => Some("ja".into()),
        Some("Tw") => Some("tw".into()),
        _ => None,
    };
    let ship_lang = prefs["zh"].as_bool().map(|zh| if zh { "zh" } else { "en" }.to_string());
    (ui_lang, ship_lang)
}

fn own_identity(ctx: &FeedbackCtx) -> (Option<i64>, Option<game::Region>, Option<String>) {
    if let Some(battle) = ctx.served.lock().unwrap().battle.as_deref() {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(battle) {
            let owner = history::battle_owner(&v);
            if owner.0.is_some() || owner.2.is_some() {
                return owner;
            }
        }
    }
    let rows = ctx.store.rows();
    if let Some(r) = rows.iter().filter(|r| r.account.is_some() || r.name.is_some()).max_by(|a, b| a.id.cmp(&b.id)) {
        let reg = r.region.or_else(|| r.account.and_then(game::Region::from_account));
        return (r.account, reg, r.name.clone());
    }
    let _held = ctx.listing.lock().unwrap_or_else(|e| e.into_inner());
    let items = history::list(&ctx.logs, &ctx.replays, &ctx.results, &ctx.defs);
    for item in &items {
        if let Some(b) = item.get("battle") {
            let owner = history::battle_owner(b);
            if owner.0.is_some() || owner.2.is_some() {
                return owner;
            }
        }
    }
    (None, None, None)
}

fn send_feedback(ctx: &FeedbackCtx, body: &str) -> String {
    send_feedback_with(ctx, body, radar_core::feedback::unix_now, local_time, |text_seal, logs_seal| {
        let r = {
            let mut g = ctx.relay.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(r) = g.as_ref() {
                r.clone()
            } else {
                let built = match relay::Relay::new(&ctx.data) {
                    Ok(r) => Arc::new(r),
                    Err(e) => return relay::FeedbackSend::Network(format!("{e:#}")),
                };
                *g = Some(built.clone());
                built
            }
        };
        if let Some(rt) = &ctx.runtime {
            rt.block_on(r.post_feedback(text_seal, logs_seal))
        } else {
            let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                Ok(rt) => rt,
                Err(e) => return relay::FeedbackSend::Network(e.to_string()),
            };
            rt.block_on(r.post_feedback(text_seal, logs_seal))
        }
    })
}

fn send_feedback_with<N, L, P>(ctx: &FeedbackCtx, body: &str, now_unix_fn: N, local_at_fn: L, post_fn: P) -> String
where
    N: Fn() -> u64,
    L: Fn() -> [u16; 6],
    P: FnOnce(radar_core::seal::SealedPack, radar_core::seal::SealedPack) -> relay::FeedbackSend,
{
    use radar_core::feedback::{self, FeedbackError, FeedbackMeta};
    let _guard = ctx.lock.lock().unwrap_or_else(|e| e.into_inner());
    let req: serde_json::Value = match serde_json::from_str(body) {
        Ok(v) => v,
        Err(_) => return fb_err("请求格式不对", "limit", feedback::DAILY_LIMIT),
    };
    let raw_text = req["text"].as_str().unwrap_or("");
    let local_at = local_at_fn();
    let today = format!("{:04}-{:02}-{:02}", local_at[0], local_at[1], local_at[2]);
    let now_unix = now_unix_fn();
    let rem = feedback::quota_remaining(&ctx.data, &today);
    if let Err(msg) = feedback::normalize_text(raw_text) {
        return fb_err(msg, "limit", rem);
    }
    if rem == 0 {
        return fb_err("今天已经发了 3 条，明天再来", "quota", 0);
    }
    let wait = feedback::cooldown_remaining(&ctx.data, now_unix);
    if wait > 0 {
        return fb_err(&format!("请 {wait} 秒后再试"), "limit", rem);
    }
    let (disk_ui, disk_ship) = ui_langs_from_disk(&ctx.data);
    let str_opt = |k: &str| req[k].as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    let (acc_id, region, player_name) = own_identity(ctx);
    let meta = FeedbackMeta {
        app_version: str_opt("app_version").or_else(|| ctx.app_version.clone()),
        exe_sha256: feedback::exe_sha256(),
        os: feedback::os_version(),
        ui_lang: str_opt("ui_lang").or(disk_ui),
        ship_name_lang: str_opt("ship_name_lang").or(disk_ship),
        data_dir_kind: radar_core::data::kind(&ctx.data).to_string(),
        game_client_version: feedback::game_client_version(&ctx.game_dir),
        region: region.map(|r| r.code().to_string()),
        player_name,
        account_id: acc_id.map(|id| id.to_string()),
        sent_at_utc: feedback::utc_now_iso(),
    };
    let profile = std::env::var("USERPROFILE").ok();
    let (text_seal, logs_seal) = match feedback::build_text_part(raw_text, &meta, profile.as_deref())
        .and_then(|tp| feedback::build_logs_part(&ctx.data, local_at, profile.as_deref()).map(|lp| (tp, lp)))
        .and_then(|(tp, lp)| feedback::seal_parts(&tp, &lp))
    {
        Ok(pair) => pair,
        Err(FeedbackError::Limit(msg)) => return fb_err(&msg, "limit", rem),
        Err(FeedbackError::Seal) => return fb_err("无法加密反馈", "seal", rem),
    };
    match post_fn(text_seal, logs_seal) {
        relay::FeedbackSend::Created(id) => {
            let done_at = local_at_fn();
            let done_today = format!("{:04}-{:02}-{:02}", done_at[0], done_at[1], done_at[2]);
            let done_unix = now_unix_fn();
            let _ = feedback::record_sent(&ctx.data, &done_today, done_unix);
            let left = feedback::quota_remaining(&ctx.data, &done_today);
            serde_json::json!({ "id": id, "remaining": left }).to_string()
        }
        relay::FeedbackSend::Existing(id) => serde_json::json!({ "id": id, "remaining": rem }).to_string(),
        relay::FeedbackSend::Quota => {
            let done_at = local_at_fn();
            let done_today = format!("{:04}-{:02}-{:02}", done_at[0], done_at[1], done_at[2]);
            let done_unix = now_unix_fn();
            let _ = feedback::mark_today_full(&ctx.data, &done_today, done_unix);
            fb_err("今天已经发了 3 条，明天再来", "quota", 0)
        }
        relay::FeedbackSend::BadRequest => fb_err("内容超出限制", "limit", rem),
        relay::FeedbackSend::Server(code) => fb_err(&format!("服务器暂不可用 ({code})"), "server", rem),
        relay::FeedbackSend::Network(_) => fb_err("连不上服务器", "net", rem),
    }
}

/// Resolves the region for the next battle: `--region` forces it, otherwise re-detects from `game_dir`.
pub(crate) fn resolve_region(game_dir: &Path, forced: Option<game::Region>, fallback: game::Region) -> (game::Region, one_battle::RegionSource) {
    if let Some(r) = forced {
        return (r, one_battle::RegionSource::Forced);
    }
    match game::detect_region(game_dir) {
        Ok(r) => (r, one_battle::RegionSource::Detected),
        Err(e) => {
            eprintln!("重认区服失败，沿用 {:?}: {e:#}", fallback);
            (fallback, one_battle::RegionSource::Guessed)
        }
    }
}

/// The region to start with when none is forced: the detected one, else the newest battle's (`rows`), else Asia, with
/// why it was not detected. The backend never stops for it: each battle detects again (`resolve_region`).
pub(crate) fn startup_region(game_dir: &Path, rows: &[Row]) -> (game::Region, Option<String>) {
    match game::detect_region(game_dir) {
        Ok(r) => (r, None),
        Err(e) => {
            // the newest row that tells one: rows merged from an older backup may have neither region nor account
            let told = rows.iter().filter_map(|r| Some((&r.id, r.region.or_else(|| r.account.and_then(game::Region::from_account))?)));
            let region = told.max_by(|a, b| a.0.cmp(b.0)).map_or(game::Region::Asia, |(_, r)| r);
            (region, Some(format!("认不出区服({e:#})，先按 {region:?} 跑，进对局时再认")))
        }
    }
}

/// Resolves the startup region and its source. Falls back to the newest battle row that tells a region, else Asia,
/// as `Guessed` so the server still opens and each battle re-detects.
fn initial_region(game_dir: &Path, forced: Option<game::Region>, rows: &[Row]) -> (game::Region, one_battle::RegionSource) {
    if let Some(r) = forced {
        return (r, one_battle::RegionSource::Forced);
    }
    let (region, why) = startup_region(game_dir, rows);
    if let Some(why) = why {
        eprintln!("{why}");
        (region, one_battle::RegionSource::Guessed)
    } else {
        (region, one_battle::RegionSource::Detected)
    }
}

fn carry_region(current: game::Region, source: one_battle::RegionSource, used: game::Region) -> game::Region {
    if source == one_battle::RegionSource::Guessed { used } else { current }
}
fn split_account_query(path: &str) -> (&str, Option<i64>) {
    let Some((base, query)) = path.split_once('?') else { return (path, None) };
    let account = query.split('&').find_map(|kv| kv.strip_prefix("account=")?.parse::<i64>().ok());
    (base, account)
}

fn write_local_key(data: &Path, key: &str) -> std::io::Result<()> {
    radar_core::cache::replace(&data.join(http::KEY_FILE), key)
}

fn remove_unread(unread: &Path) -> std::io::Result<bool> {
    if radar_core::own::absent(unread) {
        return Ok(false);
    }
    radar_core::own::remove_file(unread)?;
    Ok(true)
}

/// `data`'s `live-log`, made when it can be: one that cannot (a dangling junction under the name) costs the battles
fn make_log_dir(data: &Path) -> Result<PathBuf> {
    std::fs::create_dir_all(data)?;
    let log_dir = data.join("live-log");
    if let Err(e) = std::fs::create_dir_all(&log_dir) {
        eprintln!("留底目录建不了，只显示不留底: {e:#}");
    }
    Ok(log_dir)
}

fn listen(port: u16) -> Result<(TcpListener, u16)> {
    let listener = TcpListener::bind(("127.0.0.1", port)).with_context(|| format!("端口 {port} 用不了"))?;
    let port = listener.local_addr()?.port();
    Ok((listener, port))
}

pub(crate) async fn serve(game_dir: &Path, forced_region: Option<game::Region>, data: &Path, opts: fetch::Options, port: u16, personal: bool, use_relay: bool, beat: Option<String>, uploads: Vec<String>) -> Result<()> {
    let preload = crate::preload::start();
    // seven-day stats are asked for one player at a time, when the user opens his row (POST /recent7), never for a roster
    let opts = fetch::Options { yuyuko: false, ..opts };
    let state = Arc::new(Mutex::new(Served::default()));
    let desktop = std::env::var_os("RADAR_REPORT_PORT").is_some();
    if desktop {
        // The window holds the only input writer. A crash must also release this data folder.
        std::thread::spawn(|| {
            let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());
            std::process::exit(0);
        });
    }
    let _lock = crate::prune::lock_data(data)?;
    let (listener, port) = listen(port)?;
    // the shared stats cache
    let beat_version = beat.clone();
    let relay = use_relay.then(|| relay::Relay::new(data).map_err(|e| eprintln!("共享缓存不可用: {e:#}")).ok()).flatten().map(Arc::new);
    let (log_dir, models, expected) = (make_log_dir(data)?, models_dir(data), data.join("expected.json"));
    // for the app's window, which sends it with every POST (`http::key`), and a scoped key for the browser layout page
    write_local_key(data, http::key()).context("写不了本机接口的密钥")?;
    radar_core::cache::replace(&data.join(http::LAYOUT_KEY_FILE), http::layout_key()).context("写不了布局页的密钥")?;
    // a new install reads the battles played from now on; the older replays wait for 导入录像
    if let Err(e) = store::start_unread(data, &local_now().replace(['-', ':'], "").replace('T', "_")) {
        eprintln!("记不下从哪一局开始读: {e:#}");
    }
    // one table for both who add to it: the sync of finished replays and the settling of the battle just played
    let table = Arc::new(seen::Table::open(data.join(seen::FILE)));
    let store = Arc::new(Recent::open(Store::open(data.join("recent.jsonl")).with_seen(table.clone()).with_defs(models.join("defs"))));
    // shortcut: ShipTool refresh and import::Cfg keep the startup fallback region (and relay warm is skipped) until a restart, re-sync them if non-Asia installs commonly start with no region files
    let (mut region, init_source) = initial_region(game_dir, forced_region, &store.rows.lock().unwrap());
    let region_known = init_source != one_battle::RegionSource::Guessed;
    // 「导入录像」: the clicks, and how far the import is
    let (kick, kicked) = tokio::sync::mpsc::unbounded_channel();
    let importing = Arc::new(import::Status::default());
    let replays = vec![game_dir.join("replays"), data.join("model").join("replays")];
    // the personal correction learns from the replays already in the game folder now, and from each battle once it is settled
    let learner = personal.then(|| learn::Learner::new(game_dir, data, models.clone()));
    // what an import works with, for 录像回放 as well: set once the models are loaded
    let viewing: Arc<std::sync::OnceLock<Arc<import::Cfg>>> = Arc::default();
    // /history keeps the results it finds in a file that an imported backup and the replay import add to as well: one at a time
    let listing = Arc::new(Mutex::new(()));
    // Settler waits until the startup mode recheck + personal recheck finish before touching logs.
    let recheck_done = Arc::new(AtomicBool::new(false));
    {
        let (state, store, importing, clicked) = (state.clone(), store.clone(), importing.clone(), importing.clone());
        // finished replays: the game's own folder, and the model archive that outlives the game's 30-replay cap
        let (logs, replays, results, defs) = (log_dir.clone(), replays.clone(), data.join("history-results.json"), models.join("defs"));
        let expected = expected.clone();
        // the first sync reads every replay (seconds): on its own thread, requests meanwhile get the rows already on disk
        {
            let (store, replays, logs, table) = (store.clone(), replays.clone(), logs.clone(), table.clone());
            let (data_dir, models_dir, learner, gate) = (data.to_path_buf(), models.clone(), learner.clone(), recheck_done.clone());
            std::thread::spawn(move || {
                struct Open(Arc<AtomicBool>);
                impl Drop for Open {
                    fn drop(&mut self) {
                        self.0.store(true, Ordering::Release);
                    }
                }
                let _open = Open(gate);
                let already_checked = !radar_core::own::absent(&logs.with_file_name(history::MODES_CHECKED));
                // held over both: a sync_now of the personal correction's lookups must not take rows the recheck drops
                let mut held = store.store.lock().unwrap();
                // once: what an older version kept by the header alone, before the sync reads the stats from it
                let report = history::recheck_modes(&logs, &replays, &table);
                store.sync(&mut held, &replays, &logs);
                drop(held);
                store.ready.store(true, Ordering::Release);
                // slow (replays decoded again): after the stats lock is let go; marker waits until this finishes too
                if !already_checked {
                    let fix = || learn::recheck_personal(&data_dir, &replays, &models_dir, &report.removed, &table);
                    match &learner {
                        Some(l) => l.swapping(fix),
                        None => fix(),
                    }
                    history::mark_modes_checked(&logs, &report);
                }
            });
        }
        let (unread, learns) = (data.join(store::UNREAD_BEFORE), learner.clone());
        let data = data.to_path_buf();
        let listing = listing.clone();
        let backup = Arc::new(Backup::new(data.clone(), store.clone(), listing.clone(), learner.clone()));
        let viewing = viewing.clone();
        let feedback_relay = Arc::new(Mutex::new(relay.clone()));
        let feedback_lock = Arc::new(Mutex::new(()));
        let serve_rt = tokio::runtime::Handle::current();
        let fb_ctx = FeedbackCtx {
            data: data.clone(),
            game_dir: game_dir.to_path_buf(),
            logs: logs.clone(),
            replays: replays.clone(),
            results: results.clone(),
            defs: defs.clone(),
            listing: listing.clone(),
            served: state.clone(),
            store: store.clone(),
            relay: feedback_relay,
            runtime: Some(serve_rt.clone()),
            lock: feedback_lock,
            app_version: beat_version,
        };
        let (served, seven_file, cached, table_file, layout, vortex_http) = (
            state.clone(),
            data.join("recent7.json"),
            relay.clone(),
            data.join("expected.json"),
            data.clone(),
            Arc::new(fetch::vortex_http()?),
        );
        let long = move |path: &str, body: &str| -> Option<http::Job> {
            let import = match path {
                // the body is the account id; the server is the battle's, or else the one its id belongs to
                "/recent7" => {
                    let (file, body, cached, expected, vortex, rt) = (
                        seven_file.clone(),
                        body.to_string(),
                        cached.clone(),
                        table_file.clone(),
                        vortex_http.clone(),
                        serve_rt.clone(),
                    );
                    let id = if body.trim().starts_with('{') {
                        serde_json::from_str::<serde_json::Value>(&body).ok().and_then(|v| v["id"].as_str().map(str::to_owned)).unwrap_or_default()
                    } else {
                        body.trim().to_string()
                    };
                    let region = served.lock().unwrap().region.or_else(|| game::Region::from_account(id.trim().parse().ok()?))?;
                    return Some(Box::new(move || seven_days(&file, region, &body, cached, &expected, &vortex, &rt)));
                }
                "/feedback" => {
                    let (ctx, body) = (fb_ctx.clone(), body.to_string());
                    return Some(Box::new(move || send_feedback(&ctx, &body)));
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
                    let mut items = history::list(&logs, &replays, &results, &defs);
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
                    (id, "pulls") => Some(history::pulls(&logs, id)?.to_string()),
                    (id, "players") => Some(match live::due::Ctx::load(&expected) {
                        Some(ctx) => history::players_judged(&logs, id, &ctx, &results),
                        None => history::players(&logs, id),
                    }?.to_string()),
                    (id, "swings") => Some(serde_json::json!(history::swings(&logs, id)?).to_string()),
                    (id, "review") => {
                        let ctx = live::due::Ctx::load(&expected);
                        let mut rows = store.rows();
                        Some(
                            serde_json::json!(history::review_for(&logs, id, &replays, &results, ctx.as_ref(), &mut rows, |acc, rows| {
                                if let Some(acc) = acc {
                                    let default_id = rows
                                        .iter()
                                        .filter_map(|r| Some((r.id.as_str(), r.account?)))
                                        .max_by(|a, b| a.0.cmp(b.0))
                                        .map(|(_, a)| a);
                                    rows.retain(|r| r.account == Some(acc) || (r.account.is_none() && Some(acc) == default_id));
                                }
                            })?)
                            .to_string(),
                        )
                    }
                    _ => None,
                },
            }
        };
        let import = move || {
            // the older replays too, from now on: the import's sync and the personal correction read them
            match remove_unread(&unread) {
                Ok(true) => eprintln!("导入录像：以后旧录像也读"),
                Ok(false) => {}
                Err(e) => eprintln!("删不掉 {}: {e:#}", unread.display()),
            }
            if let Some(l) = &learns {
                l.kick();
            }
            clicked.begin();
            _ = kick.send(());
        };
        std::thread::spawn(move || http::http(listener, &state, history, import, long));
    }
    // Only the parent has this pipe. The listener is already serving and the POST key is in place.
    if desktop {
        use std::io::Write;
        writeln!(std::io::stdout(), "{port}")?;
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
            // WG's table: the encyclopedia is WG's whatever the region (ships.rs `encyclopedia`)
            match ships::Catalog::load_for(Some(file), false).fill_all(&wg, region).await {
                Ok(added) => eprintln!("船表和 WG 对过了，新增 {added} 条"),
                Err(e) => eprintln!("船表更新失败: {e:#}"),
            }
        });
    }
    if let Some(l) = &learner {
        l.kick();
    }
    let (mut seen, mut queued) = (Seen::new(), None);
    // registered now so the first battle's lookup does not wait for it
    if let Some(r) = relay.clone() {
        tokio::spawn(async move { r.warm().await });
    }
    // the online count, at start and hourly while 匿名统计 is on; the region only with the shared cache's switch too
    let beats = beat.and_then(|version| Some((relay.clone().or_else(|| relay::Relay::new(data).map(Arc::new).map_err(|e| eprintln!("在线统计不可用: {e:#}")).ok())?, version)));
    if let Some((r, version)) = beats {
        // shortcut: the region found at start; a game moved to another server is counted on the old one until a restart
        // a region guessed at start (`startup_region` / `initial_region`) is not counted as one
        let region = (use_relay && region_known).then_some(region);
        tokio::spawn(async move {
            let mut every = tokio::time::interval(Duration::from_secs(3600));
            loop {
                every.tick().await;
                let _ = r.beat(region, &version).await;
            }
        });
    }
    let mut last_task = std::time::Instant::now();
    let mut uploader = relay.as_ref().filter(|_| !uploads.is_empty()).map(|_| upload::Uploader::new(data, &log_dir, uploads.clone()).with_replays(&replays));
    // one-time upgrade refresh for older logs without capture_end
    let mut refresher = relay.as_ref().filter(|_| !uploads.is_empty()).map(|_| refresh::Refresher::new(data, &log_dir, uploads.clone()));
    // the battle being made again from its replay for the server, one at a time
    let mut again: Option<tokio::task::JoinHandle<()>> = None;
    let refresh_importing = importing.clone();
    match preload.await {
        Ok(true) => {
            if let Some(st) = crate::preload::stats() {
                eprintln!("联合模型预热完成: LIB_ID={} joint_ready=true edition={} ({:.1} ms)", st.lib_id, crate::preload::edition(Some(st)), st.elapsed_ms);
            }
        }
        Ok(false) => {
            if let Some(st) = crate::preload::stats() {
                if st.disabled {
                    eprintln!("联合模型已通过 RADAR_JOINT=0 关闭: LIB_ID={} joint_ready=false edition=disabled，使用原模型", st.lib_id);
                } else {
                    eprintln!("联合模型不可用: LIB_ID={} joint_ready=false edition={}，回退原模型", st.lib_id, crate::preload::edition(Some(st)));
                }
            }
        }
        Err(e) => eprintln!("联合模型预热任务异常 ({e})，回退原模型"),
    }
    let plans = Plans::load(opts.mode).map_err(|e| eprintln!("没有方案 A 模型，用原来的赛前模型: {e:#}")).ok();
    let blame = live::model::Blame::load();
    {
        let cfg = Arc::new(import::Cfg { data: data.into(), models: models.clone(), region, opts, personal, replays, plans, blame, listing: listing.clone(), view_busy: Default::default() });
        let _ = viewing.set(cfg.clone());
        // the personal correction's battles without seats get their players looked up: stats alone, whatever 设置 has on
        if let Some(l) = &learner {
            let lookups = import::Cfg { data: data.into(), models: models.clone(), region, opts: fetch::Options { mode: radar_core::plan_a::Mode::NoApi, ..Default::default() }, personal: false, replays: vec![game_dir.join("replays")], plans: None, blame: None, listing, view_busy: Default::default() };
            tokio::spawn(import::seats_for_learning(Arc::new(lookups), store.clone(), state.clone(), importing.clone(), l.clone()));
        }
        tokio::spawn(import::run(cfg, store, state.clone(), importing, kicked, Arc::new(|file: &Path| live::replay::read(file)), Arc::new(import::fill), learner.clone()));
    }
    let mut settle = Settle { settler: Settler::new(log_dir.clone(), game_dir.join("replays"), blame).with_due(expected).with_defs(models.join("defs")).with_seen(table).with_gate(recheck_done.clone()), current: String::new(), state: state.clone(), learner };
    loop {
        match queued.take().or_else(|| new_battle(game_dir, &mut seen)) {
            Some((file, arena)) => {
                if let Some(r) = refresher.as_mut() {
                    r.cancel_for_battle();
                }
                let (battle_region, source) = resolve_region(game_dir, forced_region, region);
                region = battle_region;
                let current = arena.date_time.clone();
                settle.current = replay_stamp(current.as_deref().unwrap_or_default());
                let mut unconfirmed = (source == one_battle::RegionSource::Guessed).then(|| arena.clone());
                let mut vote_due = std::time::Instant::now();
                let mut voted = None;
                let next = || {
                    queued = following(game_dir, &mut seen, &current);
                    // Start the same battle afresh under its confirmed realm instead of combining rows, caches and live
                    // estimates from different realms. A genuinely new battle always takes priority.
                    if queued.is_none() && unconfirmed.is_some() && std::time::Instant::now() >= vote_due {
                        vote_due = std::time::Instant::now() + Duration::from_secs(2);
                        if !state.lock().unwrap().pending_vote {
                            unconfirmed = None;
                        } else if let Some(a) = unconfirmed.take() {
                            if let Some(actual) = one_battle::late_vote(&a, data, &file, battle_region) {
                                voted = Some(actual);
                                queued = Some((file.clone(), a));
                            } else {
                                unconfirmed = Some(a);
                            }
                        }
                    }
                    queued.is_some()
                };
                match one_battle::one_battle(&file, arena, battle_region, source, data, opts, personal, plans.as_ref(), relay.as_ref(), &uploads, &state, &log_dir, &mut settle, next).await {
                    Ok(_) if voted.is_some() => {
                        region = voted.unwrap_or(region);
                        eprintln!("迟到的名单确认区服 {region:?}，重新读取本局");
                        continue;
                    }
                    Ok(used) => region = carry_region(region, source, used),
                    Err(e) => eprintln!("这一局出错: {e:#}"),
                }
                eprintln!("等待下一局…");
            }
            // short, so the lineup is on screen well under a second after the game writes the arena file
            None => {
                settle.poll();
                // only between battles, where the half second it takes holds nothing up: a finished log is packed,
                // the last battle's too (none is being played; `current` stays for its settled line on /live)
                settle.settler.pack("");
                if let Some(r) = relay.as_ref().filter(|r| r.has_task() && last_task.elapsed() >= Duration::from_secs(relay::TASK_GAP)) {
                    last_task = std::time::Instant::now();
                    let r = r.clone();
                    tokio::spawn(async move { r.work().await });
                }
                tick_upload(&recheck_done, &mut uploader, relay.as_ref(), &mut again, &viewing);
                tick_refresh(&recheck_done, &mut refresher, uploader.as_ref(), again.as_ref(), &refresh_importing, relay.as_ref(), &viewing);
                tokio::time::sleep(Duration::from_millis(500)).await
            }
        }
    }
}

/// Runs one idle upload tick (ops packing, next pack upload, and `again` replay rebuild) once startup mode recheck
/// finishes.
fn tick_upload(
    recheck_done: &AtomicBool,
    uploader: &mut Option<upload::Uploader>,
    relay: Option<&Arc<relay::Relay>>,
    again: &mut Option<tokio::task::JoinHandle<()>>,
    viewing: &Arc<std::sync::OnceLock<Arc<import::Cfg>>>,
) {
    if !recheck_done.load(Ordering::Acquire) {
        return;
    }
    if let (Some(u), Some(r)) = (uploader.as_mut(), relay) {
        u.tick(r, "");
        // made on a task of its own: lookups and a replay run take seconds, and a battle may start meanwhile
        if !r.pack_resting() {
            if let Some(w) = again.as_ref().is_none_or(|j| j.is_finished()).then(|| u.take_wanted()).flatten() {
                let (cfg, r) = (viewing.get().cloned(), r.clone());
                *again = Some(tokio::spawn(async move {
                    let pack = match cfg {
                        Some(cfg) => import::again(&cfg, &w.id).await,
                        None => None,
                    };
                    upload::send_again(&r, w, pack).await;
                }));
            }
        }
    }
}

/// Runs one idle background research1 refresh tick once startup mode recheck finishes, deferring to active imports,
/// pending ordinary uploads, and server-requested `again` replay rebuilds.
fn tick_refresh(
    recheck_done: &AtomicBool,
    refresher: &mut Option<refresh::Refresher>,
    uploader: Option<&upload::Uploader>,
    again: Option<&tokio::task::JoinHandle<()>>,
    importing: &import::Status,
    relay: Option<&Arc<relay::Relay>>,
    viewing: &Arc<std::sync::OnceLock<Arc<import::Cfg>>>,
) {
    if !recheck_done.load(Ordering::Acquire) {
        return;
    }
    let (Some(refresher), Some(relay), Some(cfg)) = (refresher.as_mut(), relay, viewing.get()) else {
        return;
    };
    if !refresher.waiting() { return; }
    if importing.busy() || again.is_some_and(|j| !j.is_finished()) || uploader.is_some_and(upload::Uploader::pending) {
        refresher.cancel_for_battle();
        return;
    }
    refresher.set_deferred(uploader.map_or_else(Default::default, upload::Uploader::deferred_ids));
    refresher.tick(relay, cfg);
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

    pub(crate) fn seen_table(&self) -> Option<Arc<seen::Table>> {
        self.seen.clone()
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
/// running, then the random summary, per-mode `summaries` (`pvp`, `ranked`, `clan`), battles of all three modes with
/// their mode and verdict, and the ships in them. Expected values and ships only from disk: no download here. When
/// `rows` span multiple accounts, `account` selects one (defaulting to the account of the most recent battle).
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
    let mut summaries = serde_json::Map::new();
    let mut verdicts: HashMap<&str, &'static str> = HashMap::new();
    if rows.iter().any(|r| r.mode == "pvp") {
        for (id, &v) in &summary.verdicts {
            verdicts.insert(id.as_str(), v);
        }
        summaries.insert("pvp".into(), serde_json::json!(&summary));
    }
    let ranked = rows.iter().any(|r| r.mode == "ranked").then(|| summary::summary_of(&rows, now, &expected, "ranked"));
    if let Some(s) = &ranked {
        for (id, &v) in &s.verdicts {
            verdicts.insert(id.as_str(), v);
        }
        summaries.insert("ranked".into(), serde_json::json!(s));
    }
    let clan = rows.iter().any(|r| r.mode == "clan").then(|| summary::summary_of(&rows, now, &expected, "clan"));
    if let Some(s) = &clan {
        for (id, &v) in &s.verdicts {
            verdicts.insert(id.as_str(), v);
        }
        summaries.insert("clan".into(), serde_json::json!(s));
    }
    let battles: serde_json::Map<String, serde_json::Value> = rows
        .iter()
        .filter(|r| matches!(r.mode.as_str(), "pvp" | "ranked" | "clan"))
        .map(|r| {
            let mut v = serde_json::json!(summary::brief(r, verdicts.get(r.id.as_str()).copied().unwrap_or(""), &expected));
            v["mode"] = serde_json::json!(r.mode);
            (r.id.clone(), v)
        })
        .collect();
    // each row's ship in its realm's table, by the client version it was played on (an id can be two ships)
    // shortcut: keyed by id, so one answer holding both realms' rows of a shared id shows one of them; split the map if
    // the all-accounts view ever mixes realms in earnest
    let tables = [false, true].map(|lesta| ships::Catalog::load_for(Some(data.join("ships-extra.json")), lesta));
    let ships: serde_json::Map<String, serde_json::Value> = rows
        .iter()
        .map(|r| (r, &tables[radar_core::live::lesta::is_client(&r.version) as usize]))
        .filter(|(r, catalog)| catalog.tier(&r.ship).is_some())
        .map(|(r, catalog)| {
            let s = catalog.get(&r.ship);
            (r.ship.clone(), serde_json::json!({ "name": s.name, "tier": s.tier, "kind": s.kind, "nation": s.nation, "lesta": s.lesta }))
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
    serde_json::json!({ "summary": summary, "summaries": summaries, "battles": battles, "ships": ships, "portrait": portrait, "accounts": accounts_json, "account": selected, "now": now, "syncing": syncing, "sync": sync, "import": importing.json(p), "import_last": importing.last_json(), "unread_before": store::unread_before(data) })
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
            let mut s = self.state.lock().unwrap();
            s.live.push(line);
            s.joint.clear_damage();
        }
    }
}

/// Each arena file looked at (`read`) and each unreadable file version already logged (`warned`), by modification
/// time (`new_battle`).
#[derive(Default)]
struct Seen {
    read: HashMap<PathBuf, SystemTime>,
    warned: HashMap<PathBuf, SystemTime>,
}

impl Seen {
    fn new() -> Self {
        Self::default()
    }
}

/// The battle the game has started since the last look: its arena file and what it says. The game writes a new
/// tempArenaInfo.json for every battle and removes it afterwards, but a crash can leave an old one in the other
/// place it writes to (`game::arenas`). So a battle is a file written since it was last seen, the newest such: an old
/// file does not come back once the live one is gone, nor hides it with a later time (a clock put back, a copy).
/// shortcut: started mid-battle beside an old file of a later time, the old one is shown and the live one taken as
/// seen; the next battle is found as usual.
fn new_battle(game_dir: &Path, seen: &mut Seen) -> Option<(PathBuf, arena::Arena)> {
    new_battle_with(game_dir, seen, |e| eprintln!("对局文件还读不了: {e:#}"))
}

fn new_battle_with(game_dir: &Path, seen: &mut Seen, mut on_err: impl FnMut(&anyhow::Error)) -> Option<(PathBuf, arena::Arena)> {
    let mut written: Vec<_> = game::arenas(game_dir).into_iter().filter(|(file, time)| seen.read.get(file) != Some(time)).collect();
    written.sort_by_key(|a| std::cmp::Reverse(a.1));
    for (i, (file, time)) in written.iter().enumerate() {
        // half written, or held by another program: nothing is marked seen for it, so the next look tries again,
        // while older files are still tried so a broken newer stale file cannot hide live battles
        match arena::read_arena(file) {
            Ok(arena) => {
                let file = file.clone();
                for (f, t) in written.into_iter().skip(i) {
                    seen.warned.remove(&f);
                    seen.read.insert(f, t);
                }
                return Some((file, arena));
            }
            Err(e) => {
                if seen.warned.get(file) != Some(time) {
                    seen.warned.insert(file.clone(), *time);
                    on_err(&e);
                }
            }
        }
    }
    None
}

/// The battle after the one of `current` (its dateTime), asked while that one runs: a touched file or half-written
/// replacement of the same battle must not restart its log. A file without a dateTime cannot be told apart, so it is
/// a new battle: dropped here, it would be marked seen and never shown.
fn following(game_dir: &Path, seen: &mut Seen, current: &Option<String>) -> Option<(PathBuf, arena::Arena)> {
    new_battle(game_dir, seen).filter(|(_, a)| a.date_time.is_none() || a.date_time != *current)
}

/// "10.12.2026 06:47:16" -> Some("20261210_064716") only when strictly DD.MM.YYYY HH:MM:SS (ASCII digits)
/// and a valid `history::is_id` / battle time.
pub(crate) fn parse_replay_stamp(date_time: &str) -> Option<String> {
    let s = date_time.trim();
    let b = s.as_bytes();
    if b.len() != 19 || !b.is_ascii() || b[2] != b'.' || b[5] != b'.' || b[10] != b' ' || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let stamp = format!("{}{}{}_{}{}{}", &s[6..10], &s[3..5], &s[0..2], &s[11..13], &s[14..16], &s[17..19]);
    (history::is_id(&stamp) && history::parse_battle_time(&stamp).is_some()).then_some(stamp)
}

/// "10.12.2026 06:47:16" -> "20261210_064716", the prefix of the replay the game will save for this battle;
/// falls back to the current local time (always a valid `history::is_id`) when `date_time` does not parse.
pub(crate) fn replay_stamp(date_time: &str) -> String {
    parse_replay_stamp(date_time).unwrap_or_else(|| local_now().replace(['-', ':'], "").replace('T', "_"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_port_reports_the_bound_loopback_even_when_the_previous_port_is_busy() {
        let (first, old) = listen(crate::DEFAULT_PORT).unwrap();
        let (second, port) = listen(crate::DEFAULT_PORT).unwrap();
        assert!(first.local_addr().unwrap().ip().is_loopback());
        assert_ne!(old, port);
        assert_ne!(port, 0);
        assert_eq!(second.local_addr().unwrap(), ([127, 0, 0, 1], port).into());
        assert!(listen(port).is_err(), "explicit ports must not silently change");
        let _peer = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        assert!(second.accept().is_ok());
    }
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
        let mut seen = Seen::new();
        write(&json[..40]); // the game is still writing
        let early = new_battle(&game, &mut seen).is_some();
        write(json);
        let found = new_battle(&game, &mut seen).map(|(_, arena)| arena.vehicles.len());
        let again = new_battle(&game, &mut seen).is_some();
        std::fs::remove_dir_all(&game).unwrap();
        assert_eq!((early, found, again), (false, Some(1), false));
    }

    /// A game folder of its own for one test, empty.
    fn game_dir(name: &str) -> PathBuf {
        let game = std::env::temp_dir().join(format!("potato-radar-stale-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&game);
        std::fs::create_dir_all(game.join("replays").join("15.11.0.0")).unwrap();
        std::fs::create_dir_all(game.join("profile")).unwrap();
        game
    }

    /// An arena file at `file` for the battle of `date_time` (none: no dateTime), modified at `time`.
    fn arena_at(file: &Path, date_time: Option<&str>, time: SystemTime) {
        let when = date_time.map(|d| format!(r#","dateTime":"{d}""#)).unwrap_or_default();
        std::fs::write(file, format!(r#"{{"vehicles":[{{"id":1,"name":"a","relation":0,"shipId":4279154384}}],"matchGroup":"pvp"{when}}}"#)).unwrap();
        std::fs::File::options().write(true).open(file).unwrap().set_modified(time).unwrap();
    }

    fn date(found: Option<(PathBuf, arena::Arena)>) -> Option<String> {
        found.and_then(|(_, a)| a.date_time)
    }

    /// A crash left an old arena file in `profile` while the game writes its battles to `replays` (and the other way
    /// round): once a battle's file is gone, the old one must not come back as a battle, over and over.
    #[test]
    fn a_stale_arena_file_elsewhere_does_not_come_back_after_each_battle() {
        for (name, stale, live) in [("profile", ["profile"].as_slice(), ["replays"].as_slice()), ("replays", &["replays", "15.11.0.0"], &["profile"])] {
            let game = game_dir(name);
            let at = |parts: &[&str]| parts.iter().fold(game.clone(), |p, part| p.join(part)).join("tempArenaInfo.json");
            let now = SystemTime::now();
            arena_at(&at(stale), Some("01.12.2026 10:00:00"), now - Duration::from_secs(86_400));
            let mut seen = Default::default();
            let startup = date(new_battle(&game, &mut seen));
            arena_at(&at(live), Some("18.12.2026 10:00:00"), now - Duration::from_secs(60));
            let first = date(new_battle(&game, &mut seen));
            std::fs::remove_file(at(live)).unwrap(); // the battle is over
            let between = date(new_battle(&game, &mut seen));
            arena_at(&at(live), Some("18.12.2026 10:20:00"), now);
            let second = date(new_battle(&game, &mut seen));
            std::fs::remove_dir_all(&game).unwrap();
            assert_eq!(
                (startup.as_deref(), first.as_deref(), between.as_deref(), second.as_deref()),
                (Some("01.12.2026 10:00:00"), Some("18.12.2026 10:00:00"), None, Some("18.12.2026 10:20:00")),
                "stale in {name}"
            );
        }
    }

    /// The old file's modification time is later than the battles' (a clock put back, a copy): the battles must still
    /// be found, not hidden behind it.
    #[test]
    fn a_stale_arena_file_from_the_future_does_not_hide_the_battles() {
        let game = game_dir("future");
        let (stale, live) = (game.join("profile").join("tempArenaInfo.json"), game.join("replays").join("tempArenaInfo.json"));
        let now = SystemTime::now();
        arena_at(&stale, Some("01.12.2026 10:00:00"), now + Duration::from_secs(3600));
        let mut seen = Default::default();
        let startup = date(new_battle(&game, &mut seen));
        arena_at(&live, Some("18.12.2026 10:00:00"), now - Duration::from_secs(60));
        let first = date(new_battle(&game, &mut seen));
        std::fs::remove_file(&live).unwrap();
        let between = date(new_battle(&game, &mut seen));
        arena_at(&live, Some("18.12.2026 10:20:00"), now);
        let second = date(new_battle(&game, &mut seen));
        std::fs::remove_dir_all(&game).unwrap();
        assert_eq!(
            (startup.as_deref(), first.as_deref(), between.as_deref(), second.as_deref()),
            (Some("01.12.2026 10:00:00"), Some("18.12.2026 10:00:00"), None, Some("18.12.2026 10:20:00"))
        );
    }

    /// While a battle runs: the same battle's file touched again is not a new battle; the next battle is, and so is
    /// one whose file has no dateTime, which used to be taken off the disk and dropped, so the battle never showed.
    #[test]
    fn the_next_battle_is_taken_while_one_runs_and_the_same_one_is_not() {
        let game = game_dir("next");
        let file = game.join("replays").join("tempArenaInfo.json");
        let now = SystemTime::now();
        let current = Some("18.12.2026 10:00:00".to_string());
        arena_at(&file, current.as_deref(), now - Duration::from_secs(600));
        let mut seen = Default::default();
        let shown = date(new_battle(&game, &mut seen));
        arena_at(&file, current.as_deref(), now - Duration::from_secs(500)); // touched by the game, same battle
        let touched = following(&game, &mut seen, &current).is_some();
        let touched_later = new_battle(&game, &mut seen).is_some();
        arena_at(&file, Some("18.12.2026 10:20:00"), now - Duration::from_secs(300));
        let next = date(following(&game, &mut seen, &current));
        arena_at(&file, None, now); // a battle whose file says no time
        let undated = following(&game, &mut seen, &Some("18.12.2026 10:20:00".into())).is_some();
        let undated_later = new_battle(&game, &mut seen).is_some();
        std::fs::remove_dir_all(&game).unwrap();
        assert_eq!((shown, touched, touched_later), (current, false, false));
        assert_eq!(next.as_deref(), Some("18.12.2026 10:20:00"));
        assert!(undated || undated_later, "a battle without dateTime was dropped");
        assert!(undated, "the battle without dateTime must end the one before it");
    }

    /// Two battles in a row without a dateTime: the second is still a new battle.
    #[test]
    fn two_battles_without_a_date_time_are_both_taken() {
        let game = game_dir("undated");
        let file = game.join("replays").join("tempArenaInfo.json");
        let now = SystemTime::now();
        arena_at(&file, None, now - Duration::from_secs(600));
        let mut seen = Default::default();
        let first = new_battle(&game, &mut seen).is_some();
        arena_at(&file, None, now);
        let second = following(&game, &mut seen, &None).is_some();
        std::fs::remove_dir_all(&game).unwrap();
        assert_eq!((first, second), (true, true));
    }

    /// The game leaves the arena file in place between battles: nothing new until it writes the next battle over it.
    #[test]
    fn an_arena_file_left_in_place_is_one_battle_until_it_is_written_again() {
        let game = game_dir("kept");
        let file = game.join("replays").join("tempArenaInfo.json");
        let now = SystemTime::now();
        arena_at(&file, Some("18.12.2026 10:00:00"), now - Duration::from_secs(600));
        let mut seen = Default::default();
        let first = date(new_battle(&game, &mut seen));
        let (again, still) = (new_battle(&game, &mut seen).is_some(), new_battle(&game, &mut seen).is_some());
        arena_at(&file, Some("18.12.2026 10:20:00"), now);
        let second = date(new_battle(&game, &mut seen));
        std::fs::remove_dir_all(&game).unwrap();
        assert_eq!((first.as_deref(), again, still, second.as_deref()), (Some("18.12.2026 10:00:00"), false, false, Some("18.12.2026 10:20:00")));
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
        let (mut rows, expected) = fixture_rows();
        let fixture: serde_json::Value = serde_json::from_str(include_str!("../../radar-core/tests/fixtures/recent_rows.json")).unwrap();
        let base = &fixture["rows"][0];
        let mut ranked = base.clone();
        ranked["id"] = serde_json::json!("20261211_230000");
        ranked["start"] = serde_json::json!("2026-12-11T23:00:00");
        ranked["mode"] = serde_json::json!("ranked");
        let mut clan = base.clone();
        clan["id"] = serde_json::json!("20261211_233000");
        clan["start"] = serde_json::json!("2026-12-11T23:30:00");
        clan["mode"] = serde_json::json!("clan");
        clan["div"] = serde_json::json!(7);
        clan["without"] = serde_json::json!(0.35);
        clan["with"] = serde_json::json!(0.50);
        clan["margin"] = serde_json::json!(0.55);
        clan["p5"] = serde_json::json!(0.62);
        rows.push_str(&format!("{ranked}\n{clan}\n"));
        let got = recent_in("rows", &[("recent.jsonl", rows), ("expected.json", expected)], false);
        assert_eq!(got["syncing"], false);
        assert!(got["sync"].is_null() && got["import"].is_null());
        assert!(close(&got["summary"]["periods"], &want["periods"]), "periods differ");
        assert!(close(&got["summary"]["days"], &want["days"]), "days differ");
        assert_eq!(got["summaries"]["pvp"], got["summary"]);
        let summary_keys: Vec<&str> = got["summaries"].as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(summary_keys, ["clan", "pvp", "ranked"]);

        let ranked_today = &got["summaries"]["ranked"]["periods"]["today"];
        assert_eq!(ranked_today["battles"], 1);
        let ship_id = ranked["ship"].as_str().unwrap();
        let e = &fixture["expected"]["data"][ship_id];
        let n = |v: f64, floor: f64| ((v - floor) / (1.0 - floor)).max(0.0);
        let dr = ranked["damage"].as_f64().unwrap() / e["average_damage_dealt"].as_f64().unwrap();
        let fr = ranked["kills"].as_f64().unwrap() / e["average_frags"].as_f64().unwrap();
        let wr = 1.0 / (e["win_rate"].as_f64().unwrap() / 100.0);
        let want_ranked_pr = 600.0 * n(dr, 0.4) + 350.0 * n(fr, 0.1) + 400.0 * n(wr, 0.7);
        let got_ranked_pr = ranked_today["pr"].as_f64().unwrap();
        assert!(got_ranked_pr.is_finite() && (got_ranked_pr - want_ranked_pr).abs() < 1e-9, "{got_ranked_pr} != {want_ranked_pr}");
        assert!(!ranked_today["verdict"].as_str().unwrap().is_empty());
        assert!(!got["summaries"]["ranked"]["verdicts"]["20261211_230000"].as_str().unwrap().is_empty());

        let clan_today = &got["summaries"]["clan"]["periods"]["today"];
        assert_eq!(clan_today["battles"], 1);
        assert!(clan_today["pr"].is_null());
        assert!(clan_today["dr"].is_null());
        assert!(clan_today["fr"].is_null());
        assert_eq!(clan_today["div"], serde_json::json!({}));
        assert!(clan_today["ships"][0]["pr"].is_null());
        assert_eq!(clan_today["verdict"], "");
        assert!(clan_today["lean"].is_null());
        assert_eq!(clan_today["wo_n"], 0);
        assert_eq!(got["summaries"]["clan"]["verdicts"]["20261211_233000"], "");
        assert!(clan_today["damage"].is_number() && clan_today["kills"].is_number() && clan_today["xp"].is_number());

        let battles = got["battles"].as_object().unwrap();
        assert_eq!(battles.len(), 69);
        assert_eq!(battles["20261211_230000"]["mode"], "ranked");
        assert!(!battles["20261211_230000"]["v"].as_str().unwrap().is_empty());
        assert_eq!(battles["20261211_233000"]["mode"], "clan");
        assert_eq!(battles["20261211_233000"]["v"], "");
        assert!(battles["20261211_233000"].get("draw").is_none());
        assert!(battles["20261211_233000"]["dr"].is_null());
        assert!(battles["20261211_233000"]["wo"].is_null());
        assert_eq!(battles["20261211_233000"]["p5"], 0.62);
        assert!(battles.values().filter(|b| b["mode"] == "pvp").count() == 67);
        assert!(battles.values().filter(|b| b["mode"] == "pvp").all(|b| !b["v"].as_str().unwrap().is_empty() && b["damage"].is_number()));
        let ships = got["ships"].as_object().unwrap();
        let catalog = ships::Catalog::load(None);
        assert!(!ships.is_empty() && ships.iter().all(|(id, s)| catalog.tier(id).is_some() && s["name"].is_string()));
        assert_eq!(got["now"], "2026-12-12T04:30:00");
    }

    #[test]
    fn review_mt1_recent_emits_clan_draw_and_omits_clan_dr_fr_div() {
        let (_, expected) = fixture_rows();
        let fixture: serde_json::Value = serde_json::from_str(include_str!("../../radar-core/tests/fixtures/recent_rows.json")).unwrap();
        let clan_id = "20261211_234500";
        let mut clan = fixture["rows"][0].clone();
        clan["id"] = serde_json::json!(clan_id);
        clan["start"] = serde_json::json!("2026-12-11T23:45:00");
        clan["mode"] = serde_json::json!("clan");
        clan["div"] = serde_json::json!(1);
        clan["win"] = serde_json::json!(false);
        clan["draw"] = serde_json::json!(true);
        let got = recent_in("clan_draw", &[("recent.jsonl", format!("{clan}\n")), ("expected.json", expected)], false);

        assert_eq!(got["battles"][clan_id]["draw"], true);
        assert_eq!(got["battles"][clan_id]["v"], "");
        assert!(got["battles"][clan_id]["dr"].is_null());

        let clan_today = &got["summaries"]["clan"]["periods"]["today"];
        assert!(clan_today["dr"].is_null() && clan_today["fr"].is_null());
        assert!(clan_today["ships"][0]["dr"].is_null() && clan_today["ships"][0]["fr"].is_null());
        assert_eq!(clan_today["div"], serde_json::json!({}));
        assert_eq!(clan_today["rows"][0]["draw"], true);
        assert!(clan_today["rows"][0]["dr"].is_null());
    }

    #[test]
    fn recent_without_rows_is_empty() {
        let got = recent_in("empty", &[], false);
        assert_eq!(got["battles"], serde_json::json!({}));
        assert_eq!(got["ships"], serde_json::json!({}));
        assert_eq!(got["summary"]["days"], serde_json::json!({}));
        assert_eq!(got["summaries"], serde_json::json!({}));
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
        let _ = std::fs::remove_dir_all(&game);
        std::fs::create_dir_all(&game).unwrap();
        assert_eq!(resolve_region(&game, None, game::Region::Ru), (game::Region::Ru, one_battle::RegionSource::Guessed));
        std::fs::write(game.join("preferences.xml"), "<active_server>WOWS ASIA</active_server>").unwrap();
        assert_eq!(resolve_region(&game, None, game::Region::Ru), (game::Region::Asia, one_battle::RegionSource::Detected));
        std::fs::write(game.join("preferences.xml"), "<active_server>WOWS EU</active_server>").unwrap();
        assert_eq!(resolve_region(&game, None, game::Region::Asia), (game::Region::Eu, one_battle::RegionSource::Detected));
        assert_eq!(resolve_region(&game, Some(game::Region::Na), game::Region::Eu), (game::Region::Na, one_battle::RegionSource::Forced));
        std::fs::remove_dir_all(&game).unwrap();
    }

    #[test]
    fn startup_region_falls_back_to_asia_when_undetectable() {
        let game = std::env::temp_dir().join(format!("potato-radar-startup-region-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&game);
        std::fs::create_dir_all(&game).unwrap();
        let got = initial_region(&game, None, &[]);
        std::fs::remove_dir_all(&game).unwrap();
        assert_eq!(got, (game::Region::Asia, one_battle::RegionSource::Guessed));
    }

    #[test]
    fn startup_region_respects_forced_and_detected_realms() {
        let game = std::env::temp_dir().join(format!("potato-radar-startup-known-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&game);
        std::fs::create_dir_all(&game).unwrap();
        let forced = initial_region(&game, Some(game::Region::Na), &[]);
        std::fs::write(game.join("preferences.xml"), "<active_server>WOWS EU</active_server>").unwrap();
        let detected = initial_region(&game, None, &[]);
        std::fs::remove_dir_all(&game).unwrap();
        assert_eq!(forced, (game::Region::Na, one_battle::RegionSource::Forced));
        assert_eq!(detected, (game::Region::Eu, one_battle::RegionSource::Detected));
    }

    #[test]
    fn carry_region_updates_only_after_guessed_battle() {
        use one_battle::RegionSource::*;
        let game = std::env::temp_dir().join(format!("potato-radar-carry-region-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&game);
        std::fs::create_dir_all(&game).unwrap();
        let next = carry_region(game::Region::Asia, Guessed, game::Region::Eu);
        assert_eq!(next, game::Region::Eu);
        assert_eq!(resolve_region(&game, None, next), (game::Region::Eu, Guessed));
        assert_eq!(carry_region(game::Region::Asia, Detected, game::Region::Eu), game::Region::Asia);
        assert_eq!(carry_region(game::Region::Asia, Forced, game::Region::Eu), game::Region::Asia);
        std::fs::remove_dir_all(&game).unwrap();
    }

    /// A game folder whose region cannot be told (or disagrees) must not stop the backend: 2026-12-18, players saw
    /// 等待战斗 forever because `serve` returned the detect error at start.
    #[test]
    fn startup_region_never_fails() {
        let game = std::env::temp_dir().join(format!("potato-radar-startup-region-never-fails-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&game);
        std::fs::create_dir_all(game.join("profile")).unwrap();
        let rows_text = fixture_rows().0;
        let mut rows: Vec<Row> = rows_text.lines().take(3).map(|l| serde_json::from_str(l).unwrap()).collect();
        (rows[0].id, rows[0].region, rows[0].account) = ("20261201_100000".into(), Some(game::Region::Na), None);
        // no region: its account tells it
        (rows[1].id, rows[1].region, rows[1].account) = ("20261210_100000".into(), None, Some(676_290_577));
        // the newest tells nothing (a row merged from an older backup): passed over
        (rows[2].id, rows[2].region, rows[2].account) = ("20261215_100000".into(), None, None);

        // no <active_server>, no log
        std::fs::write(game.join("preferences.xml"), "<root></root>").unwrap();
        let (region, why) = startup_region(&game, &rows);
        assert_eq!(region, game::Region::Eu);
        assert!(why.as_deref().is_some_and(|w| w.contains("Eu")), "{why:?}");
        // the log line gives the cause, and sends nobody to a region picker 设置 does not have
        assert!(why.as_deref().is_some_and(|w| w.contains("没有区服") && !w.contains("设置")), "{why:?}");
        assert_eq!(initial_region(&game, None, &rows), (game::Region::Eu, one_battle::RegionSource::Guessed));
        assert_eq!(startup_region(&game, &[]).0, game::Region::Asia);

        // preferences and a fresh log disagree: newer file wins (u18-8)
        let prefs_path = game.join("preferences.xml");
        let log_path = game.join("profile").join("clientrunner.log");
        std::fs::write(&prefs_path, "<active_server>WOWS ASIA</active_server>").unwrap();
        std::fs::write(&log_path, "Selected realm: eu\n").unwrap();
        let now = SystemTime::now();
        std::fs::File::options().write(true).open(&prefs_path).unwrap().set_modified(now - Duration::from_secs(3600)).unwrap();
        std::fs::File::options().write(true).open(&log_path).unwrap().set_modified(now - Duration::from_secs(60)).unwrap();
        assert_eq!(startup_region(&game, &rows[..1]), (game::Region::Eu, None));
        assert_eq!(initial_region(&game, None, &rows[..1]), (game::Region::Eu, one_battle::RegionSource::Detected));

        // detectable: no message
        std::fs::remove_file(&log_path).unwrap();
        assert_eq!(startup_region(&game, &rows), (game::Region::Asia, None));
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

    fn test_fb_ctx(dir: &Path) -> FeedbackCtx {
        let data = dir.join("data");
        let game = dir.join("game");
        let logs = dir.join("live-log");
        let results = dir.join("results");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&game).unwrap();
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::create_dir_all(&results).unwrap();
        FeedbackCtx {
            data: data.clone(),
            game_dir: game,
            logs,
            replays: vec![],
            results,
            defs: dir.join("defs"),
            listing: Arc::default(),
            served: Arc::default(),
            store: Arc::new(Recent::open(Store::open(data.join("recent.jsonl")))),
            relay: Arc::default(),
            runtime: tokio::runtime::Handle::try_current().ok(),
            lock: Arc::default(),
            app_version: Some("0.1.13".into()),
        }
    }

    #[test]
    fn feedback_r1_12_cooldown_uses_post_send_timestamp() {
        let dir = std::env::temp_dir().join(format!("potato-radar-fb-r1-12-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let ctx = test_fb_ctx(&dir);
        let clock = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(10_000));
        let c1 = clock.clone();
        let c2 = clock.clone();
        let reply: serde_json::Value = serde_json::from_str(&send_feedback_with(
            &ctx,
            r#"{"text":"测试延迟冷却"}"#,
            move || c1.load(Ordering::Relaxed),
            || [2026, 12, 18, 12, 0, 0],
            move |_, _| {
                c2.store(10_025, Ordering::Relaxed);
                relay::FeedbackSend::Created("F20261218-01020304".into())
            },
        ))
        .unwrap();
        assert_eq!(reply["id"], "F20261218-01020304");
        assert_eq!(reply["remaining"], 2);
        assert_eq!(radar_core::feedback::cooldown_remaining(&ctx.data, 10_025), radar_core::feedback::COOLDOWN_SECS);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn feedback_r1_16_send_feedback_error_kind_mapping_and_validation() {
        let dir = std::env::temp_dir().join(format!("potato-radar-fb-r1-16-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let ctx = test_fb_ctx(&dir);
        let local_fn = || [2026, 12, 18, 12, 0, 0];
        let clock = std::sync::atomic::AtomicU64::new(20_000);

        // 1. Validation & error-kind mapping
        let bad_json: serde_json::Value = serde_json::from_str(&send_feedback_with(&ctx, "{bad", || clock.load(Ordering::Relaxed), local_fn, |_, _| unreachable!())).unwrap();
        assert_eq!(bad_json["kind"], "limit");

        let empty: serde_json::Value = serde_json::from_str(&send_feedback_with(&ctx, r#"{"text":"   "}"#, || clock.load(Ordering::Relaxed), local_fn, |_, _| unreachable!())).unwrap();
        assert_eq!(empty["kind"], "limit");

        let bad_req: serde_json::Value = serde_json::from_str(&send_feedback_with(&ctx, r#"{"text":"a"}"#, || clock.load(Ordering::Relaxed), local_fn, |_, _| relay::FeedbackSend::BadRequest)).unwrap();
        assert_eq!(bad_req["kind"], "limit");

        let srv_err: serde_json::Value = serde_json::from_str(&send_feedback_with(&ctx, r#"{"text":"a"}"#, || clock.load(Ordering::Relaxed), local_fn, |_, _| relay::FeedbackSend::Server(503))).unwrap();
        assert_eq!(srv_err["kind"], "server");

        let net_err: serde_json::Value = serde_json::from_str(&send_feedback_with(&ctx, r#"{"text":"a"}"#, || clock.load(Ordering::Relaxed), local_fn, |_, _| relay::FeedbackSend::Network("timeout".into()))).unwrap();
        assert_eq!(net_err["kind"], "net");

        // 2. Existing (dedupe) keeps remaining unchanged
        let existing: serde_json::Value = serde_json::from_str(&send_feedback_with(&ctx, r#"{"text":"a"}"#, || clock.load(Ordering::Relaxed), local_fn, |_, _| relay::FeedbackSend::Existing("F20261218-aaaaaaaa".into()))).unwrap();
        assert_eq!(existing["id"], "F20261218-aaaaaaaa");
        assert_eq!(existing["remaining"], 3);

        // 3. Created + 30s cooldown
        let ok: serde_json::Value = serde_json::from_str(&send_feedback_with(&ctx, r#"{"text":"a"}"#, || clock.load(Ordering::Relaxed), local_fn, |_, _| relay::FeedbackSend::Created("F20261218-bbbbbbbb".into()))).unwrap();
        assert_eq!(ok["remaining"], 2);
        let cooling: serde_json::Value = serde_json::from_str(&send_feedback_with(&ctx, r#"{"text":"b"}"#, || 20_010, local_fn, |_, _| unreachable!())).unwrap();
        assert_eq!(cooling["kind"], "limit");

        // 4. Quota marks today full
        clock.store(20_100, Ordering::Relaxed);
        let q: serde_json::Value = serde_json::from_str(&send_feedback_with(&ctx, r#"{"text":"b"}"#, || clock.load(Ordering::Relaxed), local_fn, |_, _| relay::FeedbackSend::Quota)).unwrap();
        assert_eq!((q["kind"].as_str(), q["remaining"].as_u64()), (Some("quota"), Some(0)));
        let q2: serde_json::Value = serde_json::from_str(&send_feedback_with(&ctx, r#"{"text":"c"}"#, || 20_200, local_fn, |_, _| unreachable!())).unwrap();
        assert_eq!(q2["kind"], "quota");

        // 5. own_identity fallback: none -> store -> served.battle
        assert_eq!(own_identity(&ctx), (None, None, None));
        let (rows_text, _) = fixture_rows();
        let mut row: Row = serde_json::from_str(rows_text.lines().next().unwrap()).unwrap();
        (row.account, row.region, row.name) = (Some(2_001_000_111), Some(game::Region::Asia), Some("StorePlayer".into()));
        ctx.store.merge(vec![row]).unwrap();
        assert_eq!(own_identity(&ctx), (Some(2_001_000_111), Some(game::Region::Asia), Some("StorePlayer".into())));
        ctx.served.lock().unwrap().battle = Some(
            serde_json::json!({
                "region": "eu",
                "allies": { "players": [{ "is_self": true, "account_id": "676290577", "name": "LivePlayer" }] }
            })
            .to_string(),
        );
        assert_eq!(own_identity(&ctx), (Some(676_290_577), Some(game::Region::Eu), Some("LivePlayer".into())));

        // 6. On-demand Relay construction when started without --relay (ctx.relay == None)
        let dir2 = std::env::temp_dir().join(format!("potato-radar-fb-ondemand-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir2);
        let ctx2 = test_fb_ctx(&dir2);
        let probe = TcpListener::bind("127.0.0.1:0").unwrap();
        let dead_port = probe.local_addr().unwrap().port();
        drop(probe);
        std::fs::write(
            ctx2.data.join(relay::PLACE_FILE),
            serde_json::json!({ "urls": [format!("https://127.0.0.1:{dead_port}")], "ca": "", "issued": 1, "public": true }).to_string(),
        )
        .unwrap();
        assert!(ctx2.relay.lock().unwrap().is_none());
        let on_demand: serde_json::Value = serde_json::from_str(&send_feedback(&ctx2, r#"{"text":"on demand"}"#)).unwrap();
        assert!(ctx2.relay.lock().unwrap().is_some());
        assert_eq!(on_demand["kind"], "net");
        std::fs::remove_dir_all(&dir2).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn audit_s21_c2_send_feedback_reuses_pooled_connection_on_serve_runtime() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let accepts = Arc::new(AtomicUsize::new(0));
        let seen = Arc::new(Mutex::new(Vec::<(usize, String)>::new()));
        let (accepts_srv, seen_srv) = (accepts.clone(), seen.clone());
        let srv = tokio::spawn(async move {
            while let Ok((mut s, _)) = listener.accept().await {
                let conn_id = accepts_srv.fetch_add(1, Ordering::Relaxed) + 1;
                let seen_conn = seen_srv.clone();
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
                        let head = String::from_utf8_lossy(&buf[..end]).to_string();
                        let path = head.lines().next().and_then(|l| l.split_whitespace().nth(1)).unwrap_or("").to_string();
                        let clen: usize = head
                            .lines()
                            .find_map(|l| l.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case("content-length")).and_then(|(_, v)| v.trim().parse().ok()))
                            .unwrap_or(0);
                        while buf.len() < end + clen {
                            match s.read(&mut tmp).await {
                                Ok(0) | Err(_) => return,
                                Ok(n) => buf.extend_from_slice(&tmp[..n]),
                            }
                        }
                        buf.drain(..end + clen);
                        seen_conn.lock().unwrap().push((conn_id, path.clone()));
                        let (status, resp_body) = match path.as_str() {
                            "/v1/feedback" => ("201 Created", r#"{"id":"F20261218-01020304"}"#),
                            "/v1/lookup" => ("200 OK", r#"{"accounts":[],"clans_of":[],"ladders":[],"ticket":null,"task":null}"#),
                            _ => ("404 Not Found", "{}"),
                        };
                        let resp = format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{resp_body}", resp_body.len());
                        if s.write_all(resp.as_bytes()).await.is_err() {
                            break;
                        }
                    }
                });
            }
        });

        let dir = std::env::temp_dir().join(format!("potato-radar-audit-s21-c2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let ctx = test_fb_ctx(&dir);
        std::fs::write(
            ctx.data.join(relay::PLACE_FILE),
            serde_json::json!({ "urls": [format!("http://{addr}")], "ca": "", "issued": 1, "public": false }).to_string(),
        )
        .unwrap();
        std::fs::write(ctx.data.join("relay-key.txt"), "1.secret\n").unwrap();
        let relay = Arc::new(relay::Relay::new_plain_for_test(&ctx.data).unwrap());
        *ctx.relay.lock().unwrap() = Some(relay.clone());

        let ctx_bg = ctx.clone();
        let out = std::thread::spawn(move || send_feedback(&ctx_bg, r#"{"text":"pool reuse check"}"#)).join().unwrap();
        let reply: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(reply["id"], "F20261218-01020304", "{reply}");

        tokio::time::sleep(Duration::from_millis(20)).await;
        let ans = relay.lookup(game::Region::Asia, vec![7], vec![], vec![], 0).await;
        assert!(ans.is_some());

        drop(relay);
        drop(ctx);
        srv.abort();
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(accepts.load(Ordering::Relaxed), 1, "pooled connection must stay alive and be reused; seen={:?}", *seen.lock().unwrap());
        assert_eq!(
            *seen.lock().unwrap(),
            vec![(1, "/v1/feedback".to_string()), (1, "/v1/lookup".to_string())]
        );
    }

    #[tokio::test]
    async fn audit_i01_2_uploader_waits_for_recheck_gate() {
        let dir = std::env::temp_dir().join(format!("potato-radar-audit-i01-2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let logs = dir.join("live-log");
        let ops = dir.join(history::OPS_LOGS);
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::create_dir_all(&ops).unwrap();

        let head = serde_json::json!({
            "battle": {
                "mode": "pvp",
                "map": "45_Zigzag",
                "date_time": "16.12.2026 07:07:33",
                "allies": {"players": [{"name": "p1", "is_self": true, "ship": {"id": "3760175088"}}]},
                "enemies": {"players": [{"name": "p2", "ship": {"id": "3760175088"}}]}
            }
        });
        let jsonl = format!("{head}\n{{\"live\":{{\"sec\":0,\"p\":0.5}}}}\n");
        let pack = radar_core::log_pack::pack(jsonl.as_bytes()).unwrap();
        std::fs::write(logs.join("20261216_070733.pack"), &pack).unwrap();

        let ops_jsonl = ops.join("20261216_060000.jsonl");
        std::fs::write(&ops_jsonl, &jsonl).unwrap();
        let old = SystemTime::now() - Duration::from_secs(3600);
        std::fs::File::options().write(true).open(&ops_jsonl).unwrap().set_modified(old).unwrap();

        let relay = Arc::new(relay::Relay::new(&dir).unwrap());
        let mut uploader = Some(upload::Uploader::new(&dir, &logs, vec!["pvp".into()]));
        uploader.as_mut().unwrap().push_wanted_for_test(upload::Wanted {
            id: "20261216_070733".into(),
            battle: upload::Battle { fingerprint: "00".repeat(16), start: 1_797_372_420 / 60 },
        });
        let mut again = None;
        let viewing = Arc::default();
        let recheck_done = AtomicBool::new(false);

        tick_upload(&recheck_done, &mut uploader, Some(&relay), &mut again, &viewing);
        let ops_packed_early = ops.join("20261216_060000.pack").exists();
        let done_early = dir.join(upload::DONE_FILE).exists();
        assert!(!ops_packed_early, "ops logs must not be packed before recheck_done opens");
        assert!(ops_jsonl.exists(), "ops jsonl must stay untouched before recheck_done opens");
        assert!(!done_early, "live-log packs must not be processed/uploaded before recheck_done opens");
        assert!(again.is_none(), "again task must not spawn before recheck_done opens");

        recheck_done.store(true, Ordering::Release);
        tick_upload(&recheck_done, &mut uploader, Some(&relay), &mut again, &viewing);
        assert!(ops.join("20261216_060000.pack").exists(), "ops log should pack once gate opens");
        let done_text = std::fs::read_to_string(dir.join(upload::DONE_FILE)).unwrap_or_default();
        assert!(done_text.contains("20261216_070733"), "live-log pack should be processed once gate opens");
        assert!(again.is_some(), "again task should spawn once recheck_done opens");
        if let Some(j) = again {
            let _ = j.await;
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn refresh_waits_for_recheck_gate_and_defers_to_uploads_again_and_import() {
        let dir = std::env::temp_dir().join(format!("potato-radar-refresh-gate-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let logs = dir.join("live-log");
        let ops = dir.join(history::OPS_LOGS);
        let replays = dir.join("replays");
        for d in [&logs, &ops, &replays] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(
            dir.join(relay::PLACE_FILE),
            serde_json::json!({ "urls": ["http://127.0.0.1:1"], "ca": "", "issued": 1, "public": false }).to_string(),
        )
        .unwrap();
        std::fs::write(dir.join("relay-key.txt"), "1.secret\n").unwrap();

        let head = serde_json::json!({
            "battle": {
                "mode": "pvp",
                "map": "45_Zigzag",
                "date_time": "16.12.2026 07:07:33",
                "allies": {"players": [{"name": "p1", "is_self": true, "ship": {"id": "3760175088"}}]},
                "enemies": {"players": [{"name": "p2", "ship": {"id": "3760175088"}}]}
            }
        });
        let jsonl = format!("{head}\n{{\"live\":{{\"sec\":0,\"p\":0.5}}}}\n");
        let pack = radar_core::log_pack::pack(jsonl.as_bytes()).unwrap();
        std::fs::write(logs.join("20261216_070733.pack"), &pack).unwrap();

        let relay = Some(Arc::new(relay::Relay::new_plain_for_test(&dir).unwrap()));
        let viewing = Arc::new(std::sync::OnceLock::new());
        let _ = viewing.set(Arc::new(import::Cfg {
            data: dir.clone(),
            models: dir.join("models"),
            region: game::Region::Asia,
            opts: fetch::Options::default(),
            personal: false,
            replays: vec![replays],
            plans: None,
            blame: None,
            listing: Arc::default(),
            view_busy: Default::default(),
        }));
        let mut refresher = Some(refresh::Refresher::new(&dir, &logs, vec!["pvp".into()]));
        let mut uploader = Some(upload::Uploader::new(&dir, &logs, vec!["pvp".into()]));
        uploader.as_mut().unwrap().push_wanted_for_test(upload::Wanted {
            id: "20261216_070733".into(),
            battle: upload::Battle { fingerprint: "00".repeat(16), start: 1_797_372_420 / 60 },
        });
        let notify = Arc::new(tokio::sync::Notify::new());
        let notify_bg = notify.clone();
        let mut again = Some(tokio::spawn(async move {
            notify_bg.notified().await;
        }));
        let busy_import = import::Status::default();
        busy_import.begin();
        let idle_import = import::Status::default();
        let recheck_done = AtomicBool::new(false);
        let state_file = dir.join(refresh::STATE_FILE);

        // 1. recheck_done = false
        tick_refresh(&recheck_done, &mut refresher, None, None, &idle_import, relay.as_ref(), &viewing);
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(!state_file.exists(), "must wait for recheck_done");

        // 2. recheck_done = true, relay = None
        recheck_done.store(true, Ordering::Release);
        tick_refresh(&recheck_done, &mut refresher, None, None, &idle_import, None, &viewing);
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(!state_file.exists(), "must not run without relay");

        // 3. active import
        tick_refresh(&recheck_done, &mut refresher, None, None, &busy_import, relay.as_ref(), &viewing);
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(!state_file.exists(), "must defer while import is active");

        // 4. pending ordinary upload
        tick_refresh(&recheck_done, &mut refresher, uploader.as_ref(), None, &idle_import, relay.as_ref(), &viewing);
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(!state_file.exists(), "must defer while uploader has pending work");

        // 5. unfinished again rebuild task
        tick_refresh(&recheck_done, &mut refresher, None, again.as_ref(), &idle_import, relay.as_ref(), &viewing);
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(!state_file.exists(), "must defer while again task is running");

        // Release all blockers
        notify.notify_one();
        if let Some(j) = again.take() {
            let _ = j.await;
        }
        uploader = None;
        for _ in 0..200 {
            tick_refresh(&recheck_done, &mut refresher, uploader.as_ref(), again.as_ref(), &idle_import, relay.as_ref(), &viewing);
            if state_file.is_file() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(state_file.is_file(), "should initialize snapshot state once all blockers clear");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn audit_i01_3_unreadable_future_stale_arena_does_not_hide_live_battle() {
        let game = game_dir("audit-i01-3");
        let (stale, live) = (game.join("profile").join("tempArenaInfo.json"), game.join("replays").join("tempArenaInfo.json"));
        let now = SystemTime::now();
        let bad = r#"{"vehicles": ["#;
        std::fs::write(&stale, bad).unwrap();
        std::fs::File::options().write(true).open(&stale).unwrap().set_modified(now + Duration::from_secs(3600)).unwrap();

        let mut seen = Default::default();
        assert!(new_battle(&game, &mut seen).is_none(), "only a broken stale file exists");

        arena_at(&live, Some("18.12.2026 10:00:00"), now - Duration::from_secs(60));
        let first = date(new_battle(&game, &mut seen));
        assert_eq!(first.as_deref(), Some("18.12.2026 10:00:00"), "unreadable newer stale file must not hide live battle #1");

        std::fs::remove_file(&live).unwrap();
        assert!(new_battle(&game, &mut seen).is_none());

        arena_at(&live, Some("18.12.2026 10:20:00"), now);
        let second = date(new_battle(&game, &mut seen));
        assert_eq!(second.as_deref(), Some("18.12.2026 10:20:00"), "unreadable newer stale file must not hide live battle #2");
        assert_eq!(std::fs::read_to_string(&stale).unwrap(), bad, "game files must never be modified or deleted");

        std::fs::remove_dir_all(&game).unwrap();
    }

    #[test]
    fn audit_i01_9_unreadable_arena_is_logged_once_per_file_version() {
        let game = game_dir("audit-i01-9");
        let (stale, live) = (game.join("profile").join("tempArenaInfo.json"), game.join("replays").join("tempArenaInfo.json"));
        let now = SystemTime::now();
        let bad = r#"{"vehicles": ["#;
        std::fs::write(&stale, bad).unwrap();
        std::fs::File::options().write(true).open(&stale).unwrap().set_modified(now + Duration::from_secs(3600)).unwrap();

        let mut seen = Seen::new();
        let mut logs = Vec::new();
        for _ in 0..5 {
            assert!(new_battle_with(&game, &mut seen, |e| logs.push(format!("{e:#}"))).is_none());
        }
        assert_eq!(logs.len(), 1, "unchanged unreadable stale file must be logged once per (path, mtime): {logs:?}");

        arena_at(&live, Some("18.12.2026 10:00:00"), now - Duration::from_secs(60));
        let first = date(new_battle_with(&game, &mut seen, |e| logs.push(format!("{e:#}"))));
        assert_eq!(first.as_deref(), Some("18.12.2026 10:00:00"));
        assert_eq!(logs.len(), 1, "scanning past unchanged stale file must not re-log it");

        std::fs::remove_file(&live).unwrap();
        for _ in 0..3 {
            assert!(new_battle_with(&game, &mut seen, |e| logs.push(format!("{e:#}"))).is_none());
        }
        assert_eq!(logs.len(), 1, "still unchanged stale file must stay silent");

        std::fs::File::options().write(true).open(&stale).unwrap().set_modified(now + Duration::from_secs(7200)).unwrap();
        for _ in 0..3 {
            assert!(new_battle_with(&game, &mut seen, |e| logs.push(format!("{e:#}"))).is_none());
        }
        assert_eq!(logs.len(), 2, "new mtime on unreadable file should be logged once");

        let json = r#"{"vehicles":[{"id":1000,"name":"a","relation":0,"shipId":4279154384}],"matchGroup":"pvp"}"#;
        let write_live = |text: &str| {
            std::fs::write(&live, text).unwrap();
            std::fs::File::options().write(true).open(&live).unwrap().set_modified(now).unwrap();
        };
        write_live(&json[..40]);
        for _ in 0..3 {
            assert!(new_battle_with(&game, &mut seen, |e| logs.push(format!("{e:#}"))).is_none());
        }
        assert_eq!(logs.len(), 3, "half-written live file should be logged once per mtime while still retrying");

        write_live(json);
        let recovered = new_battle_with(&game, &mut seen, |e| logs.push(format!("{e:#}")));
        assert_eq!(recovered.map(|(_, a)| a.vehicles.len()), Some(1), "half-written live file must still be picked up at the same mtime");

        std::fs::remove_dir_all(&game).unwrap();
    }

    #[test]
    fn save_layout_uses_unique_temp_file_and_cleans_up() {
        let dir = std::env::temp_dir().join(format!("potato-radar-layout-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("layout.json.part")).unwrap();
        let ok = save_layout(&dir, r#"{"ape":true}"#);
        assert_eq!(serde_json::from_str::<serde_json::Value>(&ok).unwrap()["ok"], true);
        let file = dir.join("layout.json");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), r#"{"ape":true}"#);
        assert!(dir.join("layout.json.part").is_dir());

        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let hold = std::fs::OpenOptions::new().read(true).share_mode(0).open(&file).unwrap();
            let err = save_layout(&dir, r#"{"ape":false}"#);
            assert!(serde_json::from_str::<serde_json::Value>(&err).unwrap()["error"].is_string(), "{err}");
            drop(hold);
            assert_eq!(std::fs::read_to_string(&file).unwrap(), r#"{"ape":true}"#);
            let mut names: Vec<String> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
            names.sort();
            assert_eq!(names, ["layout.json", "layout.json.part"]);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn a_dangling_junction_at_live_log_does_not_stop_serve() {
        let root = std::env::temp_dir().join(format!("potato-radar-serve-logdir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (data, gone) = (root.join("data"), root.join("gone"));
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&gone).unwrap();
        radar_core::own::junction(&data.join("live-log"), &gone).unwrap();
        std::fs::remove_dir(&gone).unwrap();
        // what serve did before: create_dir_all fails on it, and took the whole serve down
        assert!(std::fs::create_dir_all(data.join("live-log")).is_err());
        assert_eq!(make_log_dir(&data).unwrap(), data.join("live-log"));
        assert!(!gone.exists());
        std::fs::remove_dir(data.join("live-log")).unwrap();
        assert!(radar_core::own::dir(&make_log_dir(&data).unwrap()));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn the_unread_marker_goes_only_as_a_plain_file() {
        let dir = std::env::temp_dir().join(format!("potato-radar-unread-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("elsewhere")).unwrap();
        std::fs::write(dir.join("elsewhere").join("keep.txt"), "keep").unwrap();
        let unread = dir.join("unread-before.txt");
        let absent = remove_unread(&unread).unwrap();
        std::fs::write(&unread, "x").unwrap();
        let plain = remove_unread(&unread).unwrap() && radar_core::own::absent(&unread);
        radar_core::own::junction(&unread, &dir.join("elsewhere")).unwrap();
        let linked = remove_unread(&unread).is_err() && !radar_core::own::absent(&unread) && dir.join("elsewhere").join("keep.txt").is_file();
        let _ = std::fs::remove_dir(&unread);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(!absent && plain && linked);
    }

    #[test]
    fn write_local_key_replaces_hard_link_without_overwriting_target() {
        let root = std::env::temp_dir().join(format!("potato-radar-key-hl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let outside = root.join("outside");
        let data = root.join("data");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        let victim = outside.join("victim.txt");
        std::fs::write(&victim, "secret").unwrap();
        std::fs::hard_link(&victim, data.join(http::KEY_FILE)).unwrap();

        write_local_key(&data, "new-key").unwrap();

        assert_eq!(std::fs::read_to_string(data.join(http::KEY_FILE)).unwrap(), "new-key");
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "secret");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn r4_c4_seven_days_reuses_pooled_connection_on_serve_runtime() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let accepts = Arc::new(AtomicUsize::new(0));
        let seen = Arc::new(Mutex::new(Vec::<(usize, String)>::new()));
        let (accepts_srv, seen_srv) = (accepts.clone(), seen.clone());
        let now_secs = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs();
        let week_body = serde_json::json!({
            "accounts": [],
            "clans_of": [],
            "ladders": [],
            "ticket": null,
            "task": null,
            "recent": [{
                "id": 7,
                "week": {
                    "from": now_secs - 7 * 86_400,
                    "to": now_secs,
                    "pvp": {"battles": 10, "wins": 5, "damage": 500_000, "frags": 8, "survived": 3},
                    "solo": {"battles": 0, "wins": 0, "damage": 0, "frags": 0, "survived": 0},
                    "base_xp": null,
                    "deep": null,
                    "ships": {}
                },
                "month": null
            }]
        })
        .to_string();
        let srv = tokio::spawn(async move {
            while let Ok((mut s, _)) = listener.accept().await {
                let conn_id = accepts_srv.fetch_add(1, Ordering::Relaxed) + 1;
                let seen_conn = seen_srv.clone();
                let week_body = week_body.clone();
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
                        let head = String::from_utf8_lossy(&buf[..end]).to_string();
                        let path = head.lines().next().and_then(|l| l.split_whitespace().nth(1)).unwrap_or("").to_string();
                        let clen: usize = head
                            .lines()
                            .find_map(|l| l.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case("content-length")).and_then(|(_, v)| v.trim().parse().ok()))
                            .unwrap_or(0);
                        while buf.len() < end + clen {
                            match s.read(&mut tmp).await {
                                Ok(0) | Err(_) => return,
                                Ok(n) => buf.extend_from_slice(&tmp[..n]),
                            }
                        }
                        buf.drain(..end + clen);
                        seen_conn.lock().unwrap().push((conn_id, path.clone()));
                        let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{week_body}", week_body.len());
                        if s.write_all(resp.as_bytes()).await.is_err() {
                            break;
                        }
                    }
                });
            }
        });

        let dir = std::env::temp_dir().join(format!("potato-radar-r4-c4-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(relay::PLACE_FILE),
            serde_json::json!({ "urls": [format!("http://{addr}")], "ca": "", "issued": 1, "public": false }).to_string(),
        )
        .unwrap();
        std::fs::write(dir.join("relay-key.txt"), "1.secret\n").unwrap();
        let relay = Arc::new(relay::Relay::new_plain_for_test(&dir).unwrap());
        let (file, expected) = (dir.join("recent7.json"), dir.join("expected.json"));
        let r_bg = relay.clone();
        let rt = tokio::runtime::Handle::current();
        let vortex = Arc::new(fetch::vortex_http().unwrap());
        let out = std::thread::spawn(move || seven_days(&file, game::Region::Asia, "7", Some(r_bg), &expected, &vortex, &rt)).join().unwrap();
        let reply: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(reply["recent"]["battles"], 10, "{reply}");

        tokio::time::sleep(Duration::from_millis(20)).await;
        let ans = relay.lookup(game::Region::Asia, vec![7], vec![], vec![], 0).await;
        assert!(ans.is_some());

        drop(relay);
        srv.abort();
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(accepts.load(Ordering::Relaxed), 1, "seven_days must reuse pooled connection on serve runtime; seen={:?}", *seen.lock().unwrap());
    }
}
