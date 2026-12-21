//! the history (random, ranked and clan battles: `arena::recorded`) and of an operation (`history::OPS_LOGS`) is
//! sealed by the win module (`seal`) and posted, newest first, one at a time between battles. Only the modes ticked in
//! 设置, and never a battle with a ship the public ship table does not have (a test ship: user, 2026-12-17, "上传不碰 ST
//! 和 NDA 的内容"). A battle the server wants checked is made again from the client's own replay (`again`) and that
//! pack is sent too; the replay itself never leaves the computer (user, 2026-12-17: "确实不传录像").
use crate::history::{pack_operations, parse_battle_time, OPS_LOGS};
use crate::relay::Relay;
use serde_json::Value;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::{Acquire, Relaxed, Release}};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The packs that went up (or were turned down for good), one id a line, in the data folder.
pub const DONE_FILE: &str = "pack-uploaded.txt";
/// Between two uploads at least: the server takes four a minute from a key (packs.rs).
const GAP: Duration = Duration::from_secs(15);
const BACKOFF_SECS: [u64; 4] = [60, 300, 900, 3600];
/// How often the operations' finished logs are packed.
const PACK_EVERY: Duration = Duration::from_secs(60);
/// Every mode that may go up, as the arena's match group has it: random, ranked, clan battles, operations.
pub const MODES: [&str; 4] = ["pvp", "ranked", "clan", "pve"];

// radar-relay/src/packs.rs::sound counts the envelope, not just the compressed log.
fn fits_relay(sealed_bytes: usize) -> bool {
    sealed_bytes <= 1 << 20
}

pub enum NotSent {
    Unclosed,
    NoSeal,
    Oversize,
}

pub fn prepare_upload(pack: &[u8]) -> Result<crate::seal::SealedPack, NotSent> {
    if !crate::seal::closed(pack) {
        return Err(NotSent::Unclosed);
    }
    let sealed = crate::seal::seal(pack).ok_or(NotSent::NoSeal)?;
    if fits_relay(sealed.as_bytes().len()) {
        return Ok(sealed);
    }
    drop(sealed);
    let small = crate::research::reduce_for_upload(pack).filter(|p| crate::seal::closed(p)).ok_or(NotSent::Oversize)?;
    let sealed = crate::seal::seal(&small).ok_or(NotSent::NoSeal)?;
    if !fits_relay(sealed.as_bytes().len()) {
        return Err(NotSent::Oversize);
    }
    eprintln!("封装超过 1 MiB，上传精简观测副本，原包留在本机");
    Ok(sealed)
}

pub fn seal_for_upload(pack: &[u8]) -> Option<crate::seal::SealedPack> {
    prepare_upload(pack).ok()
}

// shortcut: kept in memory only; one asked for just before the app closes is not made, the author ranks that battle
// lower, fine while audits are a few percent
pub struct Wanted {
    pub id: String,
    pub battle: Battle,
}

pub struct Uploader {
    /// The history's logs and the operations' beside it.
    logs: [PathBuf; 2],
    replays: Vec<PathBuf>,
    /// The modes ticked in 设置 (`MODES`).
    modes: Vec<String>,
    /// The ship table beside the one built in (`ships::Catalog`): what WG has told of since.
    ships: PathBuf,
    /// Packs of a mode not ticked: passed over this run, still there should it be ticked.
    passed: HashSet<String>,
    wanted: Arc<Mutex<VecDeque<Wanted>>>,
    packed: Option<Instant>,
    done_file: PathBuf,
    done: HashSet<String>,
    busy: Arc<AtomicBool>,
    /// The server's answers not read yet: the pack, and whether it is done with (sent, or never will be).
    answers: Arc<Mutex<Vec<(String, bool)>>>,
    retry_at: HashMap<String, (u32, Instant)>,
    last: Option<Instant>,
    /// This build cannot seal (no key in the module): no uploads at all.
    off: bool,
}

/// What the server is told besides the sealed bytes: the battle's fingerprint and its start in UTC minutes.
#[derive(Debug, PartialEq)]
pub struct Battle {
    pub fingerprint: String,
    pub start: u64,
}

/// The same for every player of the battle: the map and everyone's name and ship, sorted (user, 2026-12-17,
/// "按地图/对局全部玩家名字/对局用的船/时间来做哈希"). The time goes beside it, not into it: clocks differ by seconds,
/// and the server takes two starts within a quarter of an hour as one.
pub fn battle_of(head: &Value, utc_bias_minutes: i64) -> Option<Battle> {
    let b = &head["battle"];
    let map = b["map"].as_str()?;
    let mut seats: Vec<String> = ["allies", "enemies"]
        .iter()
        .flat_map(|side| b[side]["players"].as_array().into_iter().flatten())
        .map(|p| format!("{}:{}", p["name"].as_str().unwrap_or_default(), p["ship"]["id"].as_str().unwrap_or_default()))
        .collect();
    if seats.is_empty() {
        return None;
    }
    seats.sort();
    let text = format!("{map}\n{}", seats.join("\n"));
    let hash = ring::digest::digest(&ring::digest::SHA256, text.as_bytes());
    let fingerprint = hash.as_ref()[..16].iter().map(|x| format!("{x:02x}")).collect();
    let local = parse_battle_time(b["date_time"].as_str()?)?;
    let start = u64::try_from((local / 60) + utc_bias_minutes).ok()?;
    Some(Battle { fingerprint, start })
}

/// line as it is written then: the same fingerprint and start the pack's upload will name, and everyone's account and
/// ship. `mode` is the arena's match group (`pvp`, `ranked`, `clan`, `pve`).
pub fn registration(head: &Value, mode: &str, region: &str) -> Option<relay_proto::Register> {
    let b = battle_of(head, utc_bias())?;
    let number = |v: &Value| v.as_str().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    let players: Vec<&Value> = ["allies", "enemies"].iter().flat_map(|side| head["battle"][side]["players"].as_array().into_iter().flatten()).collect();
    let account = players.iter().find(|p| p["is_self"] == true).map_or(0, |p| number(&p["account_id"]));
    let roster = players.iter().map(|p| (number(&p["account_id"]), number(&p["ship"]["id"]))).collect();
    Some(relay_proto::Register { battle: b.fingerprint, start: b.start, mode: mode.into(), region: region.into(), account, roster })
}

/// Minutes to add to local time for UTC, as Windows has it now (daylight saving included).
// shortcut: the bias of now, not of the battle's day; a battle uploaded across a daylight-saving change is an hour
// off and kept as another battle, fine while uploads follow battles by minutes
pub fn utc_bias() -> i64 {
    let key = winreg::RegKey::predef(winreg::enums::HKEY_LOCAL_MACHINE).open_subkey(r"SYSTEM\CurrentControlSet\Control\TimeZoneInformation");
    key.and_then(|k| k.get_value::<u32, _>("ActiveTimeBias")).map_or(0, |b| i64::from(b as i32))
}

impl Uploader {
    pub fn new(data: &Path, logs: &Path, modes: Vec<String>) -> Self {
        let done_file = data.join(DONE_FILE);
        let done = std::fs::read_to_string(&done_file).unwrap_or_default().lines().map(str::to_owned).collect();
        let logs = [logs.to_path_buf(), logs.with_file_name(OPS_LOGS)];
        let ships = data.join("ships-extra.json");
        Self { logs, modes, ships, replays: Vec::new(), passed: HashSet::new(), wanted: Arc::default(), packed: None, done_file, done, busy: Arc::default(), answers: Arc::default(), retry_at: HashMap::new(), last: None, off: false }
    }

    pub fn with_replays(mut self, dirs: &[PathBuf]) -> Self {
        if self.modes.iter().any(|m| m == "pve") {
            self.replays = dirs.to_vec();
        }
        self
    }

    /// Nothing going up and nothing waiting to be made again.
    pub fn idle(&self) -> bool {
        !self.busy.load(Relaxed) && self.wanted.lock().unwrap().is_empty()
    }

    /// IDs of ordinary packs currently deferred in backoff so background refresh does not race them.
    pub fn deferred_ids(&self) -> HashSet<String> {
        self.retry_at.keys().cloned().collect()
    }

    /// Whether ordinary pack uploads or server-requested replay audits still have work ahead of background refresh.
    pub fn pending(&self) -> bool {
        if self.off {
            return false;
        }
        !self.idle() || !self.answers.lock().unwrap().is_empty() || self.next().is_some()
    }

    /// The next battle the server wants made again from its replay: `serve` makes it (`import::again`) and hands it to
    /// `send_again`.
    pub fn take_wanted(&mut self) -> Option<Wanted> {
        self.wanted.lock().unwrap().pop_front()
    }

    #[doc(hidden)]
    pub fn push_wanted_for_test(&mut self, wanted: Wanted) {
        self.wanted.lock().unwrap().push_back(wanted);
    }

    /// The newest packed battle not sent yet, and its file.
    fn next(&self) -> Option<(String, PathBuf)> {
        let packs = self.logs.iter().filter(|dir| crate::own::dir(dir)).flat_map(|dir| std::fs::read_dir(dir).into_iter().flatten().flatten());
        let pick = |e: std::fs::DirEntry| {
            if !e.file_type().ok()?.is_file() {
                return None;
            }
            let id = e.file_name().to_str()?.strip_suffix(".pack")?.to_owned();
            let path = e.path();
            (crate::history::is_id(&id) && crate::own::file(&path)).then_some((id, path))
        };
        let now = Instant::now();
        packs
            .filter_map(pick)
            .filter(|(id, _)| !self.done.contains(id) && !self.passed.contains(id) && !self.retry_at.get(id).is_some_and(|(_, at)| now < *at))
            .max()
    }

    fn mark(&mut self, id: &str) {
        self.done.insert(id.to_string());
        if !crate::own::absent(&self.done_file) && !crate::own::file(&self.done_file) {
            eprintln!("{DONE_FILE} 不是普通文件，不写入");
            return;
        }
        let line = std::fs::OpenOptions::new().create(true).append(true).open(&self.done_file).and_then(|mut f| writeln!(f, "{id}"));
        if let Err(e) = line {
            eprintln!("{DONE_FILE} 写不进去: {e}");
        }
    }

    /// Drains finished upload answers and updates per-pack backoff state.
    pub fn drain_answers(&mut self) {
        let answers = std::mem::take(&mut *self.answers.lock().unwrap());
        if answers.is_empty() {
            return;
        }
        let now = Instant::now();
        self.last = Some(now);
        for (id, gone) in answers {
            if gone {
                self.retry_at.remove(&id);
                self.mark(&id);
            } else {
                let attempts = self.retry_at.get(&id).map_or(0, |(n, _)| *n).saturating_add(1);
                let delay = BACKOFF_SECS[usize::try_from(attempts - 1).unwrap_or(usize::MAX).min(BACKOFF_SECS.len() - 1)];
                self.retry_at.insert(id, (attempts, now + Duration::from_secs(delay)));
            }
        }
    }

    /// Between battles (`current`, the one on show): packs the operations' finished logs now and then, and starts the
    /// next upload unless one is going, the last was under `GAP` ago or the server is resting. What the server answers
    /// is read on the next call.
    pub fn tick(&mut self, relay: &Arc<Relay>, current: &str) {
        // busy first: an upload that ends after the answers are taken must not look idle with its answer unread (it
        // would be sent again)
        let busy = self.busy.load(Acquire);
        self.drain_answers();
        if self.off || busy || self.last.is_some_and(|t| t.elapsed() < GAP) || relay.pack_resting() {
            return;
        }
        if self.packed.is_none_or(|t| t.elapsed() >= PACK_EVERY) {
            self.packed = Some(Instant::now());
            pack_operations(&self.logs[1], current, &self.replays);
        }
        let Some((id, file)) = self.next() else { return };
        let read = std::fs::read(&file).ok().and_then(|pack| {
            let head: Value = serde_json::from_slice(&crate::log_pack::head(pack.as_slice()).ok()?).ok()?;
            let battle = battle_of(&head, utc_bias())?;
            Some((pack, battle, head))
        });
        let Some((pack, battle, head)) = read else {
            eprintln!("{id}: 读不出对局，不上传");
            self.mark(&id);
            return;
        };
        if !self.modes.iter().any(|m| head["battle"]["mode"] == m.as_str()) {
            self.passed.insert(id);
            return;
        }
        // the player in a test ship (`Catalog::is_test`) keeps the battle off the server for good
        if let Some(ship) = own_test_ship(&head, &crate::ships::Catalog::load_for(Some(self.ships.clone()), false)) {
            eprintln!("{id}: 本人开的是测试船 {ship}，不上传");
            self.mark(&id);
            return;
        }
        // no whole stake chain (before the hardening, no live feed, cut short): the opener refuses it, so it is not sent
        let sealed = match prepare_upload(&pack) {
            Ok(sealed) => sealed,
            Err(NotSent::Unclosed) => {
                self.mark(&id);
                return;
            }
            Err(NotSent::NoSeal) => {
                eprintln!("这一版不能封装，对局不上传");
                self.off = true;
                return;
            }
            Err(NotSent::Oversize) => {
                eprintln!("{id}: 封装超过 1 MiB，留在本机");
                self.passed.insert(id);
                return;
            }
        };
        self.last = Some(Instant::now());
        self.busy.store(true, Relaxed);
        let (busy, answers, wanted, relay) = (self.busy.clone(), self.answers.clone(), self.wanted.clone(), relay.clone());
        tokio::spawn(async move {
            let gone = match relay.put_pack(&battle.fingerprint, battle.start, sealed).await {
                Ok((s @ (200 | 201), again)) => {
                    eprintln!("{id}: 对局传上去了({s})");
                    if again {
                        wanted.lock().unwrap().push_back(Wanted { id: id.clone(), battle });
                    }
                    true
                }
                // key temporarily refused (penalty tier 2/3 ban, 1 or 7 days): Relay::put_bytes rests, keep the pack in queue
                Ok((403, _)) => {
                    eprintln!("{id}: 钥匙暂时被拒(HTTP 403)，暂停上传稍后再试");
                    false
                }
                // not a seal, not a battle, or too big to the server: sending it again would not change that
                // (401/403/408/429 are key-level or transient refusals and may pass later)
                Ok((s @ 400..=499, _)) if !matches!(s, 401 | 403 | 408 | 429) => {
                    eprintln!("{id}: 服务器不收这一局(HTTP {s})，不再上传");
                    true
                }
                Ok((s, _)) => {
                    eprintln!("{id}: 对局没传上去，HTTP {s}，稍后再试");
                    false
                }
                Err(e) => {
                    eprintln!("{id}: 对局没传上去，稍后再试: {e:#}");
                    false
                }
            };
            answers.lock().unwrap().push((id, gone));
            busy.store(false, Release);
        });
    }

}

/// The pack `serve` made again from the battle's replay (`Uploader::take_wanted`), sealed and sent; one that cannot be
/// is let go.
pub async fn send_again(relay: &Relay, w: Wanted, pack: Option<Vec<u8>>) {
    let Some(sealed) = pack.as_deref().and_then(seal_for_upload) else {
        eprintln!("{}: 服务器要复验这一局，但没能重新生成", w.id);
        return;
    };
    match relay.put_again(&w.battle.fingerprint, w.battle.start, sealed).await {
        Ok(201) => eprintln!("{}: 复验的对局传上去了", w.id),
        r => eprintln!("{}: 复验的对局没传上去: {r:?}", w.id),
    }
}

/// The player's own ship in a log's battle (its first line) when it is a test ship (`Catalog::is_test`); the others'
/// ships do not count. Never on Lesta's server (`Catalog::plays_test_ship`), known by the log's region, the player's
/// account id, or his ship from Lesta's table (a log since 2026-12-19: the client's version, a forced region aside).
pub fn own_test_ship(head: &Value, catalog: &crate::ships::Catalog) -> Option<String> {
    use crate::game::Region;
    let me = head["battle"]["allies"]["players"].as_array()?.iter().find(|p| p["is_self"] == true)?;
    let lesta = head["battle"]["region"].as_str().and_then(Region::parse) == Some(Region::Ru)
        || me["account_id"].as_str().and_then(|a| a.parse().ok()).and_then(Region::from_account) == Some(Region::Ru)
        || me["ship"]["lesta"] == true;
    me["ship"]["id"].as_str().filter(|id| !lesta && catalog.is_test(id)).map(str::to_owned)
}

/// The game names a replay `<yyyymmdd_hhmmss>_<ship>_<map>.wowsreplay` (Lesta's `.korablireplay`), the same stamp as
/// the battle's log; it is directly in one of `dirs` or one folder down (Steam installs keep a folder per version).
pub fn find_replay(dirs: &[PathBuf], id: &str) -> Option<PathBuf> {
    let prefix = format!("{id}_");
    let entries = |d: &Path| std::fs::read_dir(d).into_iter().flatten().flatten();
    dirs.iter().flat_map(|d| entries(d)).flat_map(|e| {
        let dir = e.file_type().is_ok_and(|t| t.is_dir());
        let nested = dir.then(|| entries(&e.path())).into_iter().flatten();
        std::iter::once(e).chain(nested)
    }).find_map(|e| {
        let name = e.file_name();
        (name.to_str()?.starts_with(&prefix) && e.file_type().ok()?.is_file() && crate::live::replay::is_replay(&e.path())).then(||e.path())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relay_limit_includes_the_seal() {
        assert!(fits_relay(1 << 20));
        assert!(!fits_relay((1 << 20) + 1));
        assert!(!fits_relay(usize::MAX));
    }
    use serde_json::json;

    fn head(date: &str, order: [usize; 3]) -> Value {
        let seat = |n: usize| json!({"name": format!("p{n}"), "ship": {"id": format!("{}", 100 + n)}});
        json!({"battle": {"map": "45_Zigzag", "date_time": date,
            "allies": {"players": [seat(order[0]), seat(order[1])]}, "enemies": {"players": [seat(order[2])]}}})
    }

    #[test]
    fn every_player_of_a_battle_gets_its_fingerprint() {
        // one in Tokyo, one in Shanghai, two seconds apart, rosters in their own order
        let tokyo = battle_of(&head("16.12.2026 07:07:33", [1, 2, 3]), -540).unwrap();
        let shanghai = battle_of(&head("16.12.2026 06:07:35", [3, 1, 2]), -480).unwrap();
        assert_eq!(tokyo.fingerprint, shanghai.fingerprint);
        assert_eq!(tokyo.fingerprint.len(), 32);
        assert_eq!((tokyo.start, shanghai.start), (1_797_372_420 / 60, 1_797_372_420 / 60)); // 2026-12-15 22:07 UTC
        let other_ship = {
            let mut h = head("16.12.2026 07:07:33", [1, 2, 3]);
            h["battle"]["allies"]["players"][0]["ship"]["id"] = json!("999");
            battle_of(&h, -540).unwrap()
        };
        assert_ne!(other_ship.fingerprint, tokyo.fingerprint);
        assert_eq!(battle_of(&json!({"battle": {"map": "x", "date_time": "16.12.2026 07:07:33"}}), 0), None);
    }

    #[test]
    fn a_registration_names_the_battle_as_its_upload_will() {
        let mut h = head("16.12.2026 07:07:33", [1, 2, 3]);
        h["battle"]["allies"]["players"][0]["account_id"] = json!("2001");
        h["battle"]["allies"]["players"][0]["is_self"] = json!(true);
        h["battle"]["enemies"]["players"][0]["account_id"] = json!("2003");
        let r = registration(&h, "pvp", "asia").unwrap();
        assert_eq!(r.battle, battle_of(&h, utc_bias()).unwrap().fingerprint);
        assert_eq!((r.account, r.roster), (2001, vec![(2001, 101), (0, 102), (2003, 103)]), "a bot or an unknown account is 0");
        assert_eq!((r.mode.as_str(), r.region.as_str()), ("pvp", "asia"));
    }

    #[test]
    fn only_the_players_own_test_ship_keeps_a_battle_back() {
        let catalog = crate::ships::Catalog::load(None);
        let mut h = head("16.12.2026 07:07:33", [1, 2, 3]);
        for (side, i) in [("allies", 0), ("allies", 1), ("enemies", 0)] {
            h["battle"][side]["players"][i]["ship"]["id"] = json!("3760175088"); // Franklin D. Roosevelt
        }
        h["battle"]["allies"]["players"][0]["is_self"] = json!(true);
        assert_eq!(own_test_ship(&h, &catalog), None);
        h["battle"]["allies"]["players"][1]["ship"]["id"] = json!("1"); // in no table
        h["battle"]["enemies"]["players"][0]["ship"]["id"] = json!("3248437232"); // North Carolina 2, in testing
        assert_eq!(own_test_ship(&h, &catalog), None, "the others' test ships do not count");
        h["battle"]["allies"]["players"][0]["ship"]["id"] = json!("3248437232");
        assert_eq!(own_test_ship(&h, &catalog).as_deref(), Some("3248437232"));
        h["battle"]["allies"]["players"][0]["ship"]["id"] = json!("1");
        assert_eq!(own_test_ship(&h, &catalog).as_deref(), Some("1"));
        h["battle"]["region"] = json!("RU");
        assert_eq!(own_test_ship(&h, &catalog), None, "Lesta's battles are not filtered");
        h["battle"]["region"] = json!("ASIA");
        h["battle"]["allies"]["players"][0]["account_id"] = json!("266787088"); // a Lesta account
        assert_eq!(own_test_ship(&h, &catalog), None, "nor is a Lesta account's");
        h["battle"]["allies"]["players"][0]["account_id"] = json!("");
        h["battle"]["allies"]["players"][0]["ship"]["lesta"] = json!(true);
        assert_eq!(own_test_ship(&h, &catalog), None, "nor a ship from Lesta's table (the client's version said so), whatever region was set");
    }

    #[cfg(windows)]
    #[test]
    fn replay_lookup_does_not_descend_into_a_junction() {
        let root = std::env::temp_dir().join(format!("radar-research-junction-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let (outside, dir) = (root.join("outside"), root.join("replays"));
        std::fs::create_dir(&outside).unwrap();
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(outside.join("20261216_070733_test.wowsreplay"), b"x").unwrap();
        crate::own::junction(&dir.join("version"), &outside).unwrap();
        let found = find_replay(&[dir], "20261216_070733");
        std::fs::remove_dir_all(&root).unwrap();
        assert!(found.is_none());
    }

    #[test]
    fn a_replay_is_found_by_the_battles_stamp() {
        let dir = std::env::temp_dir().join(format!("radar-replays-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for n in ["20261216_070733_PASC020-Des-Moines_19_OC_greece.wowsreplay", "20261216_070734_x.wowsreplay", "20261216_062841_x.wowsreplay.tmp"] {
            std::fs::write(dir.join(n), b"x").unwrap();
        }
        let found = find_replay(&[PathBuf::from("no such dir"), dir.clone()], "20261216_070733").unwrap();
        assert!(found.ends_with("20261216_070733_PASC020-Des-Moines_19_OC_greece.wowsreplay"));
        assert!(find_replay(std::slice::from_ref(&dir), "20261216_062841").is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn review_c03_5_forbidden_rests_and_keeps_pack_while_413_marks_gone() {
        use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let mut head_val = head("16.12.2026 07:07:33", [1, 2, 3]);
        head_val["battle"]["mode"] = json!("pvp");
        head_val["battle"]["allies"]["players"][0]["ship"]["id"] = json!("3760175088");
        head_val["battle"]["allies"]["players"][0]["is_self"] = json!(true);
        let jsonl = format!("{}\n{{\"live\":{{\"sec\":0,\"p\":0.5}},\"stake\":\"aa\"}}\n{{\"stake\":\"bb\"}}\n", head_val);
        let pack = crate::log_pack::pack(jsonl.as_bytes()).unwrap();
        assert!(crate::seal::closed(&pack), "setup: test pack must have closed stake chain");
        assert!(crate::seal::seal(&pack).is_some(), "setup: test build must seal pack");

        async fn run_case(name: &str, status_line: &str, pack: &[u8]) -> (bool, bool, bool, usize) {
            let dir = std::env::temp_dir().join(format!("radar-upload-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let logs = dir.join("logs");
            std::fs::create_dir_all(&logs).unwrap();
            std::fs::write(logs.join("20261216_070733.pack"), pack).unwrap();

            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let hits = Arc::new(AtomicUsize::new(0));
            let hits_srv = hits.clone();
            let status_line = status_line.to_string();
            let srv = tokio::spawn(async move {
                while let Ok((mut s, _)) = listener.accept().await {
                    hits_srv.fetch_add(1, Relaxed);
                    let mut buf = [0u8; 4096];
                    let _ = s.read(&mut buf).await;
                    let resp = format!("HTTP/1.1 {status_line}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    let _ = s.write_all(resp.as_bytes()).await;
                }
            });

            std::fs::write(dir.join(crate::relay::PLACE_FILE), serde_json::to_vec(&relay_proto::Place { urls: vec![format!("http://{addr}")], ca: String::new(), issued: 1, public: false }).unwrap()).unwrap();
            std::fs::write(dir.join(crate::relay::KEY_FILE), "1.secret\n").unwrap();
            let relay = Arc::new(Relay::new_plain_for_test(&dir).unwrap());
            let mut uploader = Uploader::new(&dir, &logs, vec!["pvp".into()]);

            uploader.tick(&relay, "");
            while !uploader.idle() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            uploader.tick(&relay, "");
            // Try a second round immediately if not resting
            uploader.last = None;
            uploader.tick(&relay, "");
            while !uploader.idle() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }

            let resting = relay.resting();
            let in_done = uploader.done.contains("20261216_070733");
            let on_disk = std::fs::read_to_string(dir.join(DONE_FILE)).unwrap_or_default().lines().any(|l| l == "20261216_070733");
            let count = hits.load(Relaxed);
            srv.abort();
            let _ = std::fs::remove_dir_all(&dir);
            (resting, in_done, on_disk, count)
        }

        let (resting_403, done_403, disk_403, hits_403) = run_case("c03-5-403", "403 Forbidden", &pack).await;
        assert!(resting_403, "403 ban must put relay into resting state");
        assert!(!done_403 && !disk_403, "403 ban must not mark pack as permanently uploaded");
        assert_eq!(hits_403, 1, "resting relay must stop further upload attempts in the same period");

        let (resting_413, done_413, disk_413, hits_413) = run_case("c03-5-413", "413 Payload Too Large", &pack).await;
        assert!(!resting_413, "413 pack refusal must not trip relay resting");
        assert!(done_413 && disk_413, "413 must mark pack as gone");
        assert_eq!(hits_413, 1);
    }

    #[test]
    fn uploader_next_skips_non_id_and_directory_pack_entries() {
        let dir = std::env::temp_dir().join(format!("radar-upload-next-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let logs = dir.join("live-log");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(logs.join("20261216_070733.pack"), b"ok").unwrap();
        for bad in ["99999999_999999_extra.pack", "99999999_99999a.pack", "zzzz.pack"] {
            std::fs::write(logs.join(bad), b"bad").unwrap();
        }
        std::fs::create_dir(logs.join("20261218_999999.pack")).unwrap();

        let mut uploader = Uploader::new(&dir, &logs, vec!["pvp".into()]);
        assert_eq!(uploader.next(), Some(("20261216_070733".into(), logs.join("20261216_070733.pack"))));
        uploader.mark("20261216_070733");
        assert_eq!(uploader.next(), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn uploader_next_skips_junction_log_dir() {
        let dir = std::env::temp_dir().join(format!("radar-upload-junc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (outside, data) = (dir.join("outside"), dir.join("data"));
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(outside.join("20261219_120000.pack"), b"outside").unwrap();
        crate::own::junction(&data.join("live-log"), &outside).unwrap();

        let uploader = Uploader::new(&data, &data.join("live-log"), vec!["pvp".into()]);
        assert_eq!(uploader.next(), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn uploader_pending_tracks_queue_busy_wanted_and_off() {
        let dir = std::env::temp_dir().join(format!("radar-upload-pending-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let logs = dir.join("live-log");
        std::fs::create_dir_all(&logs).unwrap();

        let mut uploader = Uploader::new(&dir, &logs, vec!["pvp".into()]);
        assert!(!uploader.pending());

        std::fs::write(logs.join("20261216_070733.pack"), b"ok").unwrap();
        assert!(uploader.pending());

        uploader.mark("20261216_070733");
        assert!(!uploader.pending());

        uploader.push_wanted_for_test(Wanted {
            id: "20261216_070733".into(),
            battle: Battle { fingerprint: "fp".into(), start: 1 },
        });
        assert!(uploader.pending());
        assert!(uploader.take_wanted().is_some());
        assert!(!uploader.pending());

        uploader.busy.store(true, Relaxed);
        assert!(uploader.pending());
        uploader.busy.store(false, Relaxed);
        assert!(!uploader.pending());

        uploader.answers.lock().unwrap().push(("20261216_070733".into(), true));
        assert!(uploader.pending());
        uploader.answers.lock().unwrap().clear();
        assert!(!uploader.pending());

        std::fs::write(logs.join("20261216_080808.pack"), b"ok").unwrap();
        assert!(uploader.pending());
        uploader.off = true;
        assert!(!uploader.pending());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn utc_bias_and_battle_of_match_registration() {
        let mut h = head("16.12.2026 07:07:33", [1, 2, 3]);
        h["battle"]["allies"]["players"][0]["account_id"] = json!("2001");
        h["battle"]["allies"]["players"][0]["is_self"] = json!(true);
        let b = battle_of(&h, utc_bias()).unwrap();
        let r = registration(&h, "pvp", "asia").unwrap();
        assert_eq!((r.battle, r.start), (b.fingerprint, b.start));
    }

    #[test]
    fn uploader_backs_off_failed_pack_and_advances_to_older_pack() {
        let dir = std::env::temp_dir().join(format!("radar-upload-backoff-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let logs = dir.join("live-log");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(logs.join("20261216_070733.pack"), b"old").unwrap();
        std::fs::write(logs.join("20261216_080808.pack"), b"new").unwrap();

        let mut uploader = Uploader::new(&dir, &logs, vec!["pvp".into()]);
        assert_eq!(uploader.next().unwrap().0, "20261216_080808");
        assert!(uploader.pending());

        // Transient failure on the newest pack defers it and selects the older one instead.
        uploader.answers.lock().unwrap().push(("20261216_080808".into(), false));
        uploader.drain_answers();
        assert_eq!(uploader.next().unwrap().0, "20261216_070733");
        assert!(uploader.pending());

        // Transient failure on the older pack too leaves pending() false so research1 is not starved.
        uploader.answers.lock().unwrap().push(("20261216_070733".into(), false));
        uploader.drain_answers();
        assert!(uploader.next().is_none());
        assert!(!uploader.pending());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
