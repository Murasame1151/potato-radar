//! radar-cli [ARENA_OR_REPLAY] [--game DIR] [--region ASIA|NA|EU|RU|CN] [--karma] [--yuyuko] [--force] [--pretty]
//! Without a file, uses the newest tempArenaInfo.json of the detected game.
//! Players looked up in the last 6 hours come from the cache; `--force` ignores it.
//!
//! radar-cli serve [--port N] [--game DIR] [--region R] [--karma] [--yuyuko] [--model noapi|full] [--personal] [--relay] [--beat VERSION] [--upload pvp,ranked,clan,pve]
//! `--beat VERSION`: tell the cache this install, of the app's VERSION, is running, at start and hourly; with `--relay` also the region
//! Stays running for the UI: whenever the game starts a battle it builds the battle view (with the
//!   GET /battle -> the current (or last) battle view, 204 before the first battle
//!   GET /live   -> the latest live line (same shape as `watch`), 204 until the battle has started
//!   GET /frames -> every live line of this battle so far, as a JSON array (for a UI opened mid-battle)
//!   GET /history -> every battle in live-log, newest first: {id, battle, result, duration}; result
//!                   ("win"/"loss"/"draw") and duration (s) are null until the finished replay has them
//!   GET /history/<id>/curve -> [[sec, p], ...]; /history/<id>/players -> every player's damage, sinking and
//!                   战犯 mark at the end (204 when the log has none). Damage is what the client saw, then the
//!                   real one (`exact`) as soon as the finished replay is there; /live gets that as a last line
//!   GET /recent -> the player's recent random, ranked and clan battles, from recent.jsonl after taking in new replays:
//!                   {summary: {periods, days, verdicts}, summaries: {pvp?, ranked?, clan?},
//!                   battles: {id: the card row with its mode and verdict ("" for clan)},
//!                   ships: {id: {name, tier, kind, nation}}, now, syncing} (local time; `summary` stays random only,
//!                   empty modes may be omitted from `summaries`). Never waits for a sync: while one runs it answers from
//!                   the rows so far, `syncing: true`
//!                   then has `import: {phase: "parse"|"fill", done, total, waiting: [id]}` until it is done
//!   POST /backup/export, /backup/import (body: the zip's path) -> the user's own records to a zip, and one merged in
//!   POST /refresh -> asks again, at once, for the players of this battle whose lookup failed (202; they show
//!                   as pending in /battle). Only for the app's own page: any other Origin, or a request without
//!                   this run's key (`X-Radar-Key`, from `local-api.key` in the data folder), gets 403
//! Players whose lookup failed for a passing reason are also asked for again by themselves, 10 s after the
//! last round ended and at most three times.
//! Every battle is also kept as %LOCALAPPDATA%\potato-radar\live-log\<yyyymmdd_hhmmss>.jsonl: the battle
//! view first, then every live line. The name is the finished replay's prefix, so predictions can be
//! compared with results later. Once the battle is over the log is packed into <yyyymmdd_hhmmss>.pack
//!
//! radar-cli unpack LIVE_LOG_DIR_OR_PACK OUT_DIR
//! Packed logs as the JSONL they were made from, into OUT_DIR, for tools that read the lines themselves.
//!
//! radar-cli watch [ARENA_OR_REPLAY] [--stream FILE] [options above]
//! Follows the battle being played: one JSON line per update of the game's temp.wowsreplay (`--stream`,
//! by default the one beside the arena file) with the live state, the win probability and the weight of
//! every ship and capture point. Ends when the game empties the file at battle end.
//!
//! radar-cli simulate REPLAY OUT [--speed N]
//! Writes a finished replay's packet stream to OUT the way the game writes temp.wowsreplay, N times
//! faster than it was played (default 30), then empties it. For trying `watch` without a battle:
//! `radar-cli watch REPLAY --stream OUT`.
mod backup;
mod capture;
mod cw;
mod feed;
mod http;
mod import;
pub(crate) mod joint;
mod learn;
mod one_battle;
mod preload;
mod prune;
mod refresh;
mod refresh_build;
mod serve;

use anyhow::{bail, Context, Result};
use feed::{LiveFeed, Plans, Poll};
/// Where the server keeps the key its POSTs need, and the header that carries it (the app's window sends it).
pub use http::{KEY_FILE, KEY_HEADER, LAYOUT_KEY_FILE};
use radar_core::plan_a::{self, seat};
use radar_core::{arena, battle, cache, expected, fetch, game, live, ships, win};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Bind to an OS-assigned port. The window asks for the actual number on its private pipe.
pub const DEFAULT_PORT: u16 = 0;

/// True when the binary was linked against an explicit external `RADAR_MODEL_LIB_DIR` instead of the legacy fallback.
pub fn linked_external() -> bool {
    radar_joint::LINKED_EXTERNAL
}

/// The whole command line, also run by radar-app: the window starts its own exe again with `serve`.
#[tokio::main]
pub async fn run() -> Result<()> {
    let mut args = std::env::args().skip(1).peekable();
    let mode = args.next_if(|a| matches!(a.as_str(), "watch" | "simulate" | "serve" | "unpack" | "prune-bots")).unwrap_or_default();
    let (mut files, mut game_dir, mut region, mut pretty, mut force, mut stream, mut speed, mut port) = (Vec::new(), None, None, false, false, None, 30.0, DEFAULT_PORT);
    let mut personal = false;
    let mut use_relay = false;
    let mut beat: Option<String> = None;
    let mut uploads: Vec<String> = Vec::new();
    let mut dry_run = false;
    let mut opts = fetch::Options::default();
    while let Some(a) = args.next() {
        match a.as_str() {
            "--game" => game_dir = args.next().map(PathBuf::from),
            "--region" => region = Some(game::Region::parse(&args.next().unwrap_or_default()).context("区服只能是 ASIA/NA/EU/RU/CN")?),
            "--karma" => opts.karma = true,
            "--yuyuko" => opts.yuyuko = true,
            "--model" => opts.mode = args.next().as_deref().and_then(plan_a::Mode::parse).context("--model 只能是 noapi 或 full")?,
            "--personal" => personal = true,
            "--relay" => use_relay = true,
            "--beat" => beat = Some(args.next().context("--beat 要带程序的版本号")?),
            // the modes whose battles go up (`upload::MODES`), comma-separated; none without it
            "--upload" => uploads = args.next().map(|m| m.split(',').filter(|m| radar_core::upload::MODES.contains(m)).map(str::to_owned).collect()).unwrap_or_default(),
            "--dry-run" => dry_run = true,
            "--force" => force = true,
            "--pretty" => pretty = true,
            "--stream" => stream = args.next().map(PathBuf::from),
            "--speed" => speed = args.next().and_then(|v| v.parse().ok()).filter(|v: &f64| v.is_finite() && *v >= 0.01).context("--speed 要一个不小于 0.01 的数")?,
            "--port" => port = args.next().and_then(|v| v.parse().ok()).context("--port 要一个端口号")?,
            s if s.starts_with("--") => bail!("未知参数 {s}"),
            _ => files.push(PathBuf::from(a)),
        }
    }
    if mode == "simulate" {
        let [replay, out] = files.as_slice() else { bail!("用法: radar-cli simulate REPLAY OUT [--speed N]") };
        return simulate(replay, out, speed);
    }
    if mode == "unpack" {
        let [from, to] = files.as_slice() else { bail!("用法: radar-cli unpack <live-log 目录或 .pack 文件> <输出目录>") };
        return unpack(from, to);
    }
    let game_dir = game_dir.or_else(|| game::discover_games().into_iter().next());
    let data = radar_core::data::dir();
    std::fs::create_dir_all(&data)?;
    if mode == "prune-bots" {
        return prune::run(&data, game_dir.as_deref(), dry_run);
    }
    if mode == "serve" {
        let game_dir = game_dir.context("找不到游戏目录，请用 --game 指定")?;
        return serve::serve(&game_dir, region, &data, opts, port, personal, use_relay, beat, uploads).await;
    }
    let file = match files.into_iter().next() {
        Some(f) => f,
        None => game::latest_arena(game_dir.as_deref().context("找不到游戏目录，请用 --game 指定")?).context("replays 下没有 tempArenaInfo.json")?.0,
    };
    let region = match region {
        Some(r) => r,
        None => game::detect_region(game_dir.as_deref().context("找不到游戏目录，请用 --game 或 --region 指定")?)?,
    };

    let started = Instant::now();
    let (arena, view) = load_battle(&file, region, &data, opts, force, mode != "watch").await?;
    eprintln!("{} | {:?} | {} 人 | {:.1}s", file.display(), region, arena.vehicles.len(), started.elapsed().as_secs_f64());
    if mode == "watch" {
        let models = models_dir(&data);
        let plan = Plans::load(opts.mode).map_err(|e| eprintln!("没有方案 A 模型: {e:#}")).ok();
        let mut feed = LiveFeed::open(&arena, &view, &models, Some(&stream.unwrap_or_else(|| game::live_replay(&file))), &data.join("expected.json"), plan.map(|p| (p, seat::Session::default(), None)))?;
        loop {
            match feed.poll()? {
                Poll::Ended => {
                    eprintln!("对局结束");
                    return Ok(());
                }
                Poll::Line(line) => println!("{line}"),
                Poll::Idle => {}
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    }
    println!("{}", if pretty { serde_json::to_string_pretty(&view)? } else { serde_json::to_string(&view)? });
    Ok(())
}

/// Every packed log in the folder `from`, or the one file, as the JSONL it was made from, into the folder `to`.
fn unpack(from: &Path, to: &Path) -> Result<()> {
    let packed = |p: &PathBuf| p.extension().is_some_and(|x| x == "pack");
    let files: Vec<PathBuf> = if from.is_dir() { std::fs::read_dir(from)?.flatten().map(|e| e.path()).filter(packed).collect() } else { vec![from.into()] };
    std::fs::create_dir_all(to)?;
    for file in &files {
        let jsonl = radar_core::log_pack::unpack(&std::fs::read(file)?).with_context(|| file.display().to_string())?;
        std::fs::write(to.join(file.with_extension("jsonl").file_name().context("没有文件名")?), jsonl)?;
    }
    eprintln!("{} 份日志解到 {}", files.len(), to.display());
    Ok(())
}

/// exported. The win models are in the win module.
fn models_dir(data: &Path) -> PathBuf {
    std::env::var_os("RADAR_MODELS").map(Into::into).unwrap_or_else(|| data.join("model").join("export"))
}

/// What completing the ship catalogue and downloading the expected values came to: failures are logged, and
/// without expected values the rows go unscored.
fn completed(filled: Result<()>, expected: Result<expected::ExpectedMap>) -> expected::ExpectedMap {
    if let Err(e) = filled {
        eprintln!("船表补全失败: {e:#}");
    }
    expected.unwrap_or_else(|e| {
        eprintln!("{e:#}");
        Default::default()
    })
}

/// The arena's map name as the win models know it.
fn map_id(arena: &arena::Arena) -> &str {
    arena.map_name.as_deref().unwrap_or_default().trim_start_matches("spaces/")
}

fn battle_plan(arena: &arena::Arena, region: game::Region, opts: fetch::Options, cache: &cache::PlayerCache, force: bool) -> fetch::Plan {
    let names: Vec<String> = arena.vehicles.iter().map(|v| v.name.clone()).collect();
    let mut plan = cache.plan(region, &names, opts, if force { 0 } else { cache::FRESH_SECS });
    plan.mark_bots(arena);
    plan
}

fn standalone_roster(file: &Path, arena: &arena::Arena, region: game::Region, data: &Path) -> std::collections::HashMap<String, live::replay::RosterAccount> {
    let cn = region == game::Region::Cn && !arena.lesta();
    let is_cw = cw::is_wg_cw(arena, region);
    if !cn && !is_cw {
        return std::collections::HashMap::new();
    }
    if live::replay::is_replay(file) {
        let Some(version) = arena.client_version_from_xml.as_deref() else {
            return std::collections::HashMap::new();
        };
        let Ok(defs) = live::Defs::load(&models_dir(data).join("defs"), version) else {
            return std::collections::HashMap::new();
        };
        let Ok((_, stream)) = live::replay::read(file) else {
            return std::collections::HashMap::new();
        };
        if cn {
            live::replay::matched_cn_accounts_from_stream(defs, &stream, arena).unwrap_or_default()
        } else {
            live::replay::matched_wg_clan_accounts_from_stream(defs, &stream, arena).unwrap_or_default()
        }
    } else if cn {
        one_battle::checked_cn_ids(arena, data, file).unwrap_or_default()
    } else {
        one_battle::checked_wg_clan_ids(arena, data, file).unwrap_or_default()
    }
}

fn standalone_plan(file: &Path, arena: &arena::Arena, region: game::Region, data: &Path, opts: fetch::Options, players: &cache::PlayerCache, force: bool) -> fetch::Plan {
    if region != game::Region::Cn && !cw::is_wg_cw(arena, region) {
        return battle_plan(arena, region, opts, players, force);
    }
    let roster = standalone_roster(file, arena, region, data);
    players.live_plan_with_age(region, arena, opts, &roster, if force { 0 } else { cache::FRESH_SECS })
}

/// Arena file -> battle view: ship catalogue, expected values and player stats (cached), then the scores.
/// `with_win` adds the pre-battle win rate.
async fn load_battle(file: &Path, region: game::Region, data: &Path, opts: fetch::Options, force: bool, with_win: bool) -> Result<(arena::Arena, battle::BattleView)> {
    let arena = arena::read_arena(file)?;
    let opts = opts.of(&arena);
    let is_cw = cw::is_wg_cw(&arena, region);
    let clients = fetch::Clients::new()?;
    let mut catalog = ships::Catalog::load_for(Some(data.join("ships-extra.json")), arena.lesta());
    let mut players = cache::PlayerCache::load(Some(data.join("players.json")));
    let ids: Vec<String> = arena.vehicles.iter().map(|v| v.ship_id.clone()).collect();
    let plan = standalone_plan(file, &arena, region, data, opts, &players, force);
    let expected_file = data.join("expected.json");
    let fetch_raws = async {
        let mut raws = plan.players.clone();
        if is_cw {
            cw::fetch_plan(&clients, region, &plan, opts, |i, update| raws[i].apply(update)).await;
            players.store_wg_clan(&plan, &raws, opts, true);
        } else {
            fetch::fetch_progressive(&clients, region, &plan, opts, |i, update| raws[i].apply(update)).await;
            players.store(region, &plan, &raws, opts, true);
        }
        raws
    };
    let (filled, expected, raws) = tokio::join!(catalog.fill_missing(&clients.wg, region, &ids), expected::load(&clients.wg, &expected_file), fetch_raws);
    let expected = completed(filled, expected);
    if let Err(e) = players.save() {
        eprintln!("玩家缓存保存失败: {e:#}");
    }
    let mut view = battle::build(&arena, region, raws, &catalog, &expected);
    if with_win && !win::clan(&view) {
        view.win = win::predict(&view, map_id(&arena));
        view.win.margin = view.win.margin.filter(|p| p.is_finite());
    }
    Ok((arena, view))
}

fn simulate(replay: &Path, out: &Path, speed: f64) -> Result<()> {
    const BURST_S: f32 = 2.0; // the game appends about every 2 s of play
    // as the game writes it: `watch` renumbers a Lesta stream itself
    let (_, stream) = live::replay::read_raw(replay)?;
    let mut file = std::fs::File::create(out)?;
    let (mut pos, mut written, mut due) = (0, 0, BURST_S);
    while let Some(p) = live::replay::next_packet(&stream, &mut pos) {
        if p.time >= due {
            // stop a few bytes short: the real file does not grow on packet boundaries either
            let end = pos.saturating_sub(7).max(written);
            file.write_all(&stream[written..end])?;
            (written, due) = (end, p.time + BURST_S);
            std::thread::sleep(Duration::from_secs_f64(BURST_S as f64 / speed));
        }
    }
    file.write_all(&stream[written..])?;
    std::thread::sleep(Duration::from_secs(2));
    file.set_len(0)?;
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn battle_plan_marks_key_bots_in_event_and_keeps_humans() {
        let event_arena = arena::parse_arena_bytes(
            br#"{"vehicles":[{"id":1,"name":"IDS_SNIPER_ME","relation":0,"shipId":1},{"id":2,"name":"IDS_BER_TR_1","relation":2,"shipId":1},{"id":3,"name":"IDS_OP_CONVOY_FLAGSHIP","relation":2,"shipId":1},{"id":4,"name":":Bot:","relation":2,"shipId":1},{"id":5,"name":"IDS_SNIPER_ALLY","relation":1,"shipId":1},{"id":6,"name":"IDS_SNIPER_ME","relation":2,"shipId":1}],"matchGroup":"event","playersPerTeam":12}"#,
        )
        .unwrap();
        let mut cache = cache::PlayerCache::load(None);
        let seed_plan = cache.plan(game::Region::Asia, &["IDS_SNIPER_ME".to_string(), "IDS_SNIPER_ALLY".to_string()], fetch::Options::default(), cache::KEEP_SECS);
        cache.store(
            game::Region::Asia,
            &seed_plan,
            &[
                fetch::RawPlayer {
                    account_id: Some("11111".into()),
                    status: fetch::Status::Ready,
                    ..fetch::RawPlayer::new("IDS_SNIPER_ME")
                },
                fetch::RawPlayer {
                    account_id: Some("12345".into()),
                    status: fetch::Status::Ready,
                    ..fetch::RawPlayer::new("IDS_SNIPER_ALLY")
                },
            ],
            fetch::Options::default(),
            true,
        );

        let plan = battle_plan(&event_arena, game::Region::Asia, fetch::Options::default(), &cache, false);
        // Seat 0 (IDS_SNIPER_ME, relation 0, cached): exempted purely by own-seat relation == 0.
        assert_eq!(plan.players[0].status, fetch::Status::Ready);
        assert_eq!(plan.players[0].account_id.as_deref(), Some("11111"));
        for i in 1..=3 {
            assert_eq!(plan.players[i].status, fetch::Status::Bot, "seat {i} must be marked Bot");
            assert!(!plan.need_stats[i] && !plan.need_extras[i] && plan.players[i].pending.is_empty());
        }
        // Seat 4 (IDS_SNIPER_ALLY, relation 1, cached without this battle's roster proof): marked Bot, not exempted by players.json.
        assert_eq!(plan.players[4].status, fetch::Status::Bot);
        assert!(plan.players[4].account_id.is_none());
        assert!(!plan.need_stats[4] && !plan.need_extras[4] && plan.players[4].pending.is_empty());
        // Seat 5 (IDS_SNIPER_ME, relation 2, same name as cached self): marked Bot, not exempted by self's cache or name.
        assert_eq!(plan.players[5].status, fetch::Status::Bot);
        assert!(plan.players[5].account_id.is_none());
        assert!(!plan.need_stats[5] && !plan.need_extras[5] && plan.players[5].pending.is_empty());

        // Uncached own seat with key-bot name is also exempted by relation == 0.
        let uncached_me_arena = arena::parse_arena_bytes(
            br#"{"vehicles":[{"id":1,"name":"IDS_BER_TR_1","relation":0,"shipId":1},{"id":2,"name":"IDS_BER_TR_1","relation":2,"shipId":1}],"matchGroup":"event","playersPerTeam":12}"#,
        )
        .unwrap();
        let uncached_plan = battle_plan(&uncached_me_arena, game::Region::Asia, fetch::Options::default(), &cache::PlayerCache::load(None), false);
        assert_ne!(uncached_plan.players[0].status, fetch::Status::Bot);
        assert!(uncached_plan.need_stats[0]);
        assert_eq!(uncached_plan.players[1].status, fetch::Status::Bot);

        let pvp_arena = arena::parse_arena_bytes(
            br#"{"vehicles":[{"id":1,"name":"IDS_SNIPER","relation":0,"shipId":1}],"matchGroup":"pvp","playersPerTeam":12}"#,
        )
        .unwrap();
        let pvp_cache = cache::PlayerCache::load(None);
        let pvp_plan = battle_plan(&pvp_arena, game::Region::Asia, fetch::Options::default(), &pvp_cache, false);
        assert_ne!(pvp_plan.players[0].status, fetch::Status::Bot);
        assert!(pvp_plan.need_stats[0]);
    }
}

#[cfg(test)] mod phase2_tests;
