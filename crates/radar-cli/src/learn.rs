//! start (the user, 2026-12-12: "游戏目录里本来就有玩家的随机replay可以用把"), after each battle it is that battle.
use anyhow::{bail, Context, Result};
use radar_core::live::{self, replay};
use radar_core::plan_a::personal::{self, Adapter, Personal};
use radar_core::plan_a::{seat, Mode, M5_S};
use radar_model_sys::{call, op, LearnIn, LearnOut, StepIn};
use radar_core::recent::{digest, store};
use radar_core::{arena, battle, cache, expected, fetch, game, ships};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

/// Unfinished replays older than a day never receive a results packet (game closed mid-battle).
const STALE: Duration = Duration::from_secs(86_400);

/// Runs `learn` on its own thread when asked, one run at a time.
#[derive(Clone)]
pub struct Learner {
    game_dir: PathBuf,
    data: PathBuf,
    region: game::Region,
    models: PathBuf,
    running: Arc<AtomicBool>,
    /// Asked for while a run was under way: that run goes round once more.
    again: Arc<AtomicBool>,
    /// Replays already settled in this process (taken, taken before, or not a random battle): not decrypted again.
    looked: Arc<Mutex<HashSet<String>>>,
}

impl Learner {
    pub fn new(game_dir: &Path, data: &Path, region: game::Region, models: PathBuf) -> Self {
        Self { game_dir: game_dir.into(), data: data.into(), region, models, running: Arc::default(), again: Arc::default(), looked: Arc::default() }
    }

    /// Starts a run, or has the one under way look again once it is done (a battle settled meanwhile).
    pub fn kick(&self) {
        self.again.store(true, Ordering::Release);
        if self.running.swap(true, Ordering::AcqRel) {
            return;
        }
        let me = self.clone();
        std::thread::spawn(move || {
            /// `running` goes back to false however the thread ends, a panic too: later kicks still start runs.
            struct Done(Arc<AtomicBool>);
            impl Drop for Done {
                fn drop(&mut self) {
                    self.0.store(false, Ordering::Release);
                }
            }
            let _done = Done(me.running.clone());
            while me.again.swap(false, Ordering::AcqRel) {
                let mut looked = me.looked.lock().unwrap_or_else(|e| e.into_inner());
                match learn(&me.game_dir, &me.data, me.region, &me.models, &mut looked) {
                    Ok(0) => {}
                    Ok(n) => eprintln!("个人修正学了 {n} 局"),
                    Err(e) => eprintln!("个人修正没学成: {e:#}"),
                }
            }
        });
    }

    /// After it every replay is looked at again, against whatever is on disk now.
    pub fn swapping<T>(&self, swap: impl FnOnce() -> T) -> T {
        let mut looked = self.looked.lock().unwrap_or_else(|e| e.into_inner());
        let out = swap();
        looked.clear();
        drop(looked);
        self.kick();
        out
    }
}

/// Takes every finished random battle in `game_dir`'s replays that is not in `looked` and not yet taken by the
pub fn learn(game_dir: &Path, data: &Path, region: game::Region, models: &Path, looked: &mut HashSet<String>) -> Result<usize> {
    // one model for every battle, whatever 设置 runs: the full one needs clan data an old battle no longer has
    if !Mode::NoApi.available() {
        bail!("没有方案 A 模型");
    }
    let hyper = Mode::NoApi.hyper();
    let mut files = Vec::new();
    store::replays(&game_dir.join("replays"), &mut files);
    // what every player on this machine has taken or passed over already: those replays are not decrypted again
    let mut mine: HashMap<i64, Personal> = HashMap::new();
    for path in std::fs::read_dir(data).into_iter().flatten().flatten().map(|e| e.path()) {
        let account = path.file_name().and_then(|n| n.to_str()?.strip_prefix("personal-")?.strip_suffix(".json")?.parse().ok());
        if let Some(account) = account {
            // one that is there but cannot be read now stops the run: going on would write a fresh one over it
            mine.insert(account, personal::read(&path, hyper)?);
        }
    }
    let known = |id: &str| looked.contains(id) || mine.values().any(|m| m.pre.seen.iter().any(|s| s == id));
    let mut files: Vec<(String, PathBuf)> = files.into_iter().filter_map(|f| Some((store::replay_id(f.file_name()?.to_str()?)?.to_string(), f))).filter(|(id, _)| !known(id)).collect();
    files.sort();
    files.dedup_by(|a, b| a.0 == b.0);
    if files.is_empty() {
        return Ok(0);
    }
    let catalog = ships::Catalog::load(Some(data.join("ships-extra.json")));
    let expected = expected::cached(&data.join("expected.json")).unwrap_or_default();
    let players = cache::PlayerCache::load(Some(data.join("players.json")));
    let (log_dir, results) = (data.join("live-log"), data.join("history-results.json"));
    let mut taken = 0;
    for (id, file) in files {
        match one(hyper, &file, &id, region, models, &catalog, &expected, &players, &log_dir, &results, data, &mut mine) {
            Ok(Some(took)) => {
                taken += usize::from(took);
                looked.insert(id);
            }
            Ok(None) => {} // not over yet: looked at again next time
            // also looked at again next time: the game may have been writing it, or the file was locked
            Err(e) => eprintln!("个人修正这次跳过 {id}: {e:#}"),
        }
    }
    Ok(taken)
}

/// One replay: Some(true) taken, Some(false) nothing to take (not a random battle, stale without results, or taken before), None unfinished.
#[allow(clippy::too_many_arguments)]
fn one(hyper: personal::Hyper, file: &Path, id: &str, region: game::Region, models: &Path, catalog: &ships::Catalog, expected: &expected::ExpectedMap, players: &cache::PlayerCache, log_dir: &Path, results_cache: &Path, data: &Path, mine: &mut HashMap<i64, Personal>) -> Result<Option<bool>> {
    let (arena_json, stream) = replay::read(file)?;
    let Some(results) = replay::results(&stream) else {
        let stale = file
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| SystemTime::now().duration_since(t).ok())
            .is_some_and(|age| age >= STALE);
        if !arena::human_random_json(&arena_json) || stale {
            if let Some(account) = replay::owner_account(file) {
                let file_of = personal::file(data, account);
                if !mine.contains_key(&account) {
                    mine.insert(account, personal::read(&file_of, hyper)?);
                }
                if mine[&account].pre.seen.iter().any(|s| s == id) {
                    return Ok(Some(false));
                }
                let mut me = mine[&account].clone();
                me.pre.pass(id);
                personal::save(&me, &file_of)?;
                mine.insert(account, me);
                return Ok(Some(false));
            }
        }
        return Ok(None);
    };
    let account = results["accountDBID"].as_i64().context("结算里没有本人")?;
    let file_of = personal::file(data, account);
    if !mine.contains_key(&account) {
        mine.insert(account, personal::read(&file_of, hyper)?);
    }
    let kept = &mine[&account];
    if kept.pre.seen.iter().any(|s| s == id) {
        return Ok(Some(false));
    }
    // changed on a copy, kept only once on disk: a failed save leaves the battle to the next run
    let mut me = kept.clone();
    let took = teach_battle(&arena_json, &stream, &results, file, id, account, region, models, catalog, expected, players, log_dir, results_cache, &mut me)?;
    personal::save(&me, &file_of)?;
    mine.insert(account, me);
    Ok(Some(took))
}

#[allow(clippy::too_many_arguments)]
fn teach_battle(arena_json: &serde_json::Value, stream: &[u8], results: &serde_json::Value, file: &Path, id: &str, account: i64, region: game::Region, models: &Path, catalog: &ships::Catalog, expected: &expected::ExpectedMap, players: &cache::PlayerCache, log_dir: &Path, results_cache: &Path, me: &mut Personal) -> Result<bool> {
    // only human-only random battles teach it; bot-padded random battles and other modes are passed over below
    if !arena::human_random_json(arena_json) {
        me.pre.pass(id);
        return Ok(false);
    }
    let row = digest::row(arena_json, results, id).context("结算读不懂")?;
    let arena = arena::parse_arena_bytes(&serde_json::to_vec(arena_json)?)?;
    let region = crate::import::replay_region(file, region, id);
    // the players as the cache has them now (a battle long gone has no stats of its own any more), as the battle shows them
    let names: Vec<String> = arena.vehicles.iter().map(|v| v.name.clone()).collect();
    let raws = players.plan(region, &names, fetch::Options::default(), u64::MAX).players;
    let view = battle::build(&arena, region, raws, catalog, expected);
    let session = seat::Session::from_history(log_dir, results_cache, expected, &view.date_time);
    // the roster and the battle up to 5:00 (no definitions for an older client: the pre-battle part alone)
    let decoded = arena.client_version_from_xml.as_deref().and_then(|v| live::Defs::load(&models.join("defs"), v).ok()).map(|defs| {
        let mut f = live::Follower::new(live::Decoder::new(defs));
        f.feed(stream);
        f
    });
    // without the user's team from the stream the minute-5 part is left out: its sides would be a guess
    let decoded = decoded.as_ref().and_then(|f| Some((f, f.decoder.me()?.team?)));
    let my_team = decoded.map_or(0, |(_, team)| team);
    let ask = LearnIn {
        view: seat::plan_view(&view, &session),
        roster: decoded.map(|(f, _)| live::model::frame_players(&f.decoder)).unwrap_or_default(),
        my_team,
        account,
        m5: decoded.map(|(f, _)| f).filter(|_| row.duration > M5_S).and_then(|f| live::model::m5_in(&f.decoder, &f.snaps)),
    };
    let learned = call::<_, Option<LearnOut>>(op::LEARN, &ask).context("方案 A 模型没算出来")?.context("阵容里没有本人")?;
    if !learned.z_pre.is_finite() {
        me.pre.pass(id);
        return Ok(false);
    }
    let (cls, div) = (learned.cls, learned.in_div);
    let (took, pre) = step(&me.pre, learned.z_pre, row.win, &cls, div, None, id)?;
    me.pre = pre;
    if !took {
        me.pre.pass(id);
    }
    if let Some((z, worth)) = learned.m5.filter(|(z, _)| z.is_finite()) {
        me.m5 = step(&me.m5, z, row.win, &cls, div, worth.filter(|w| w.is_finite()), id)?.1;
    }
    Ok(took)
}

pub(crate) fn rebuild_personal(account: i64, seen_ids: &[String], replay_dirs: &[PathBuf], data: &Path, fallback_region: game::Region, models: &Path) -> Result<Personal> {
    if !Mode::NoApi.available() {
        bail!("没有方案 A 模型");
    }
    let hyper = Mode::NoApi.hyper();
    let mut files = Vec::new();
    for dir in replay_dirs {
        store::replays(dir, &mut files);
    }
    let by_id: HashMap<String, PathBuf> = files.into_iter().filter_map(|f| Some((store::replay_id(f.file_name()?.to_str()?)?.to_string(), f))).collect();
    let catalog = ships::Catalog::load(Some(data.join("ships-extra.json")));
    let expected = expected::cached(&data.join("expected.json")).unwrap_or_default();
    let players = cache::PlayerCache::load(Some(data.join("players.json")));
    let (log_dir, results) = (data.join("live-log"), data.join("history-results.json"));
    let mut ids = seen_ids.to_vec();
    ids.sort();
    ids.dedup();
    let mut me = Personal::new(hyper);
    for id in ids {
        let file = by_id.get(&id).with_context(|| format!("{id}: 找不到录像文件，无法精确重算"))?;
        let (arena_json, stream) = replay::read(file)?;
        match replay::results(&stream) {
            Some(res) => {
                teach_battle(&arena_json, &stream, &res, file, &id, account, fallback_region, models, &catalog, &expected, &players, &log_dir, &results, &mut me)?;
            }
            None => {
                me.pre.pass(&id);
            }
        }
    }
    Ok(me)
}

fn step(adapter: &Adapter, z: f64, won: bool, cls: &str, in_div: bool, worth: Option<f64>, id: &str) -> Result<(bool, Adapter)> {
    let ask = StepIn { adapter: adapter.clone(), z, won, cls: cls.into(), in_div, worth, id: id.into() };
    call::<_, (bool, Adapter)>(op::STEP, &ask).context("个人修正没算出来")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The warm start over this machine's game folder, on a copy of the data folder: every random battle is taken once,
    /// a second run takes none, and a fresh process (a new `looked`) takes none either.
    #[test]
    #[ignore = "reads the replays and the data folder of this machine"]
    fn the_game_folders_replays_are_taken_once() {
        let local = radar_core::data::dir();
        let game = PathBuf::from(r"D:\World_of_Warships");
        let data = std::env::temp_dir().join(format!("potato-radar-learn-{}", std::process::id()));
        std::fs::create_dir_all(&data).unwrap();
        for f in ["ships-extra.json", "expected.json", "players.json", "history-results.json"] {
            let _ = std::fs::copy(local.join(f), data.join(f));
        }
        let models = local.join("model").join("export");
        let started = std::time::Instant::now();
        let mut looked = HashSet::new();
        let taken = learn(&game, &data, game::Region::Asia, &models, &mut looked).unwrap();
        let secs = started.elapsed().as_secs_f64();
        let again = learn(&game, &data, game::Region::Asia, &models, &mut looked).unwrap();
        let fresh = learn(&game, &data, game::Region::Asia, &models, &mut HashSet::new()).unwrap();
        let files: Vec<_> = std::fs::read_dir(&data).unwrap().flatten().map(|e| e.path()).filter(|p| p.file_name().unwrap().to_str().unwrap().starts_with("personal-")).collect();
        for f in &files {
            let me: Personal = serde_json::from_slice(&std::fs::read(f).unwrap()).unwrap();
            eprintln!("{}: 赛前学了 {} 局，第 5 分钟 {} 局；个人 300 秒伤害 {:?}", f.display(), me.pre.n_battles, me.m5.n_battles, me.m5.usual_w);
        }
        std::fs::remove_dir_all(&data).unwrap();
        eprintln!("学了 {taken} 局，{secs:.1}s；再跑 {again}，新进程 {fresh}");
        assert!(taken > 0);
        assert_eq!((again, fresh), (0, 0));
    }

    fn run_learn_on_fixture(tag: &str, replay_name: &str, bytes: &[u8]) -> (usize, usize, Personal) {
        let root = std::env::temp_dir().join(format!("potato-radar-learn-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (game, data, models) = (root.join("game"), root.join("data"), root.join("models"));
        for d in [game.join("replays"), data.clone(), models.clone()] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(game.join("replays").join(replay_name), bytes).unwrap();
        let mut looked = HashSet::new();
        let taken = learn(&game, &data, game::Region::Asia, &models, &mut looked).unwrap();
        let fresh = learn(&game, &data, game::Region::Asia, &models, &mut HashSet::new()).unwrap();
        let me = personal::read(&personal::file(&data, 2900000001), Mode::NoApi.hyper()).unwrap();
        std::fs::remove_dir_all(&root).unwrap();
        (taken, fresh, me)
    }

    #[test]
    fn bot_padded_random_battle_is_skipped_and_remembered() {
        let bytes = include_bytes!("../tests/fixtures/bot_padded_random.wowsreplay");
        let (taken, fresh, me) = run_learn_on_fixture("bots", "20261215_000001_bot.wowsreplay", bytes);
        assert_eq!((taken, fresh), (0, 0));
        assert_eq!((me.pre.n_battles, me.m5.n_battles), (0, 0));
        assert!(me.pre.seen.iter().any(|s| s == "20261215_000001"));
    }

    #[test]
    fn non_finite_logit_is_not_learned_and_not_reopened() {
        let bytes = include_bytes!("../tests/fixtures/one_sided_random.wowsreplay");
        let (taken, fresh, me) = run_learn_on_fixture("nan", "20261215_000002_onesided.wowsreplay", bytes);
        assert_eq!((taken, fresh), (0, 0));
        assert_eq!(me.pre.n_battles, 0);
        assert!(me.pre.s0.is_finite() && me.pre.h0.is_finite());
        assert!(me.pre.seen.iter().any(|s| s == "20261215_000002"));
    }

    #[test]
    fn unfinished_non_random_or_stale_replays_are_passed_and_not_reopened() {
        let make_unfinished = |arena_json: &[u8]| {
            // Blowfish-ECB encrypted zlib stream of empty payload (replay::results returns None).
            const EMPTY_STREAM: [u8; 8] = [0x77, 0x73, 0x6a, 0xe7, 0x42, 0xfc, 0xe1, 0x50];
            let mut out = vec![0x12, 0x32, 0x34, 0x11];
            out.extend_from_slice(&3u32.to_le_bytes());
            for blk in [arena_json, b"{}", b"2900000001.12345"] {
                out.extend_from_slice(&(blk.len() as u32).to_le_bytes());
                out.extend_from_slice(blk);
            }
            out.extend_from_slice(&8u32.to_le_bytes());
            out.extend_from_slice(&8u32.to_le_bytes());
            out.extend_from_slice(&EMPTY_STREAM);
            out
        };

        let root = std::env::temp_dir().join(format!("potato-radar-learn-unfinished-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (game, data, models) = (root.join("game"), root.join("data"), root.join("models"));
        std::fs::create_dir_all(game.join("replays")).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&models).unwrap();

        let pve = make_unfinished(br#"{"vehicles":[{"id":1,"name":"Player_01","relation":0,"shipId":3248404240}],"matchGroup":"pve","playersPerTeam":7}"#);
        let pvp = make_unfinished(br#"{"vehicles":[{"id":1,"name":"Player_01","relation":0,"shipId":3248404240}],"matchGroup":"pvp","playersPerTeam":12}"#);
        let stale_path = game.join("replays").join("20261215_044127_stale.wowsreplay");
        let fresh_path = game.join("replays").join("20261216_120000_fresh.wowsreplay");
        std::fs::write(game.join("replays").join("20261212_235733_pve.wowsreplay"), &pve).unwrap();
        std::fs::write(&stale_path, &pvp).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&stale_path)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(90_000))
            .unwrap();
        std::fs::write(&fresh_path, &pvp).unwrap();

        let mut looked = HashSet::new();
        assert_eq!(learn(&game, &data, game::Region::Asia, &models, &mut looked).unwrap(), 0);
        // pve and stale pvp are remembered in seen and looked; fresh pvp is not
        assert!(looked.contains("20261212_235733"));
        assert!(looked.contains("20261215_044127"));
        assert!(!looked.contains("20261216_120000"));
        let me = personal::read(&personal::file(&data, 2900000001), Mode::NoApi.hyper()).unwrap();
        assert_eq!(me.pre.n_battles, 0);
        assert!(me.pre.seen.iter().any(|s| s == "20261212_235733"));
        assert!(me.pre.seen.iter().any(|s| s == "20261215_044127"));
        assert!(!me.pre.seen.iter().any(|s| s == "20261216_120000"));
        // second fresh-process run only retries the fresh replay, never the two passed ones
        let mut fresh_looked = HashSet::new();
        assert_eq!(learn(&game, &data, game::Region::Asia, &models, &mut fresh_looked).unwrap(), 0);
        assert!(fresh_looked.is_empty());
        std::fs::remove_dir_all(&root).unwrap();
    }
}
