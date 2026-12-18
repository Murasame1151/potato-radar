//! the history (random, ranked and clan battles: `arena::recorded`) and of an operation (`history::OPS_LOGS`) is
//! sealed by the win module (`seal`) and posted, newest first, one at a time between battles. Only the modes ticked in
//! 设置, and never a battle with a ship the public ship table does not have (a test ship: user, 2026-12-17, "上传不碰 ST
//! 和 NDA 的内容"). A battle the server wants checked is made again from the client's own replay (`again`) and that
//! pack is sent too; the replay itself never leaves the computer (user, 2026-12-17: "确实不传录像").
use crate::history::{pack_quiet, parse_battle_time, OPS_LOGS};
use crate::relay::Relay;
use serde_json::Value;
use std::collections::{HashSet, VecDeque};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The packs that went up (or were turned down for good), one id a line, in the data folder.
pub const DONE_FILE: &str = "pack-uploaded.txt";
/// Between two uploads at least: the server takes four a minute from a key (packs.rs).
const GAP: Duration = Duration::from_secs(15);
/// How often the operations' finished logs are packed.
const PACK_EVERY: Duration = Duration::from_secs(60);
/// Every mode that may go up, as the arena's match group has it: random, ranked, clan battles, operations.
pub const MODES: [&str; 4] = ["pvp", "ranked", "clan", "pve"];

// shortcut: kept in memory only; one asked for just before the app closes is not made, the author ranks that battle
// lower, fine while audits are a few percent
pub struct Wanted {
    pub id: String,
    pub battle: Battle,
}

pub struct Uploader {
    /// The history's logs and the operations' beside it.
    logs: [PathBuf; 2],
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
fn utc_bias() -> i64 {
    let key = winreg::RegKey::predef(winreg::enums::HKEY_LOCAL_MACHINE).open_subkey(r"SYSTEM\CurrentControlSet\Control\TimeZoneInformation");
    key.and_then(|k| k.get_value::<u32, _>("ActiveTimeBias")).map_or(0, |b| i64::from(b as i32))
}

impl Uploader {
    pub fn new(data: &Path, logs: &Path, modes: Vec<String>) -> Self {
        let done_file = data.join(DONE_FILE);
        let done = std::fs::read_to_string(&done_file).unwrap_or_default().lines().map(str::to_owned).collect();
        let logs = [logs.to_path_buf(), logs.with_file_name(OPS_LOGS)];
        let ships = data.join("ships-extra.json");
        Self { logs, modes, ships, passed: HashSet::new(), wanted: Arc::default(), packed: None, done_file, done, busy: Arc::default(), answers: Arc::default(), last: None, off: false }
    }

    /// Nothing going up and nothing waiting to be made again.
    pub fn idle(&self) -> bool {
        !self.busy.load(Relaxed) && self.wanted.lock().unwrap().is_empty()
    }

    /// The next battle the server wants made again from its replay: `serve` makes it (`import::again`) and hands it to
    /// `send_again`.
    pub fn take_wanted(&mut self) -> Option<Wanted> {
        self.wanted.lock().unwrap().pop_front()
    }

    /// The newest packed battle not sent yet, and its file.
    fn next(&self) -> Option<(String, PathBuf)> {
        let packs = self.logs.iter().flat_map(|dir| std::fs::read_dir(dir).into_iter().flatten().flatten());
        let id = |e: &std::fs::DirEntry| e.file_name().to_str()?.strip_suffix(".pack").map(str::to_owned);
        packs.filter_map(|e| Some((id(&e)?, e.path()))).filter(|(id, _)| !self.done.contains(id) && !self.passed.contains(id)).max()
    }

    fn mark(&mut self, id: &str) {
        self.done.insert(id.to_string());
        let line = std::fs::OpenOptions::new().create(true).append(true).open(&self.done_file).and_then(|mut f| writeln!(f, "{id}"));
        if let Err(e) = line {
            eprintln!("{DONE_FILE} 写不进去: {e}");
        }
    }

    /// Between battles (`current`, the one on show): packs the operations' finished logs now and then, and starts the
    /// next upload unless one is going, the last was under `GAP` ago or the server is resting. What the server answers
    /// is read on the next call.
    pub fn tick(&mut self, relay: &Arc<Relay>, current: &str) {
        let answers = std::mem::take(&mut *self.answers.lock().unwrap());
        for (id, gone) in answers {
            if gone {
                self.mark(&id);
            }
        }
        if self.off || self.busy.load(Relaxed) || self.last.is_some_and(|t| t.elapsed() < GAP) || relay.resting() {
            return;
        }
        if self.packed.is_none_or(|t| t.elapsed() >= PACK_EVERY) {
            self.packed = Some(Instant::now());
            pack_quiet(&self.logs[1], current);
        }
        let Some((id, file)) = self.next() else { return };
        self.last = Some(Instant::now());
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
            self.last = None;
            return;
        }
        // the player in a test ship (`Catalog::is_test`) keeps the battle off the server for good
        if let Some(ship) = own_test_ship(&head, &crate::ships::Catalog::load(Some(self.ships.clone()))) {
            eprintln!("{id}: 本人开的是测试船 {ship}，不上传");
            self.mark(&id);
            self.last = None;
            return;
        }
        // no whole stake chain (before the hardening, no live feed, cut short): the opener refuses it, so it is not sent
        if !crate::seal::closed(&pack) {
            self.mark(&id);
            self.last = None; // nothing went out: the next one need not wait
            return;
        }
        let Some(sealed) = crate::seal::seal(&pack) else {
            eprintln!("这一版不能封装，对局不上传");
            self.off = true;
            return;
        };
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
                // not a seal or not a battle to the server: sending it again would not change that
                Ok((400, _)) => true,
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
            busy.store(false, Relaxed);
        });
    }

}

/// The pack `serve` made again from the battle's replay (`Uploader::take_wanted`), sealed and sent; one that cannot be
/// is let go.
pub async fn send_again(relay: &Relay, w: Wanted, pack: Option<Vec<u8>>) {
    let Some(sealed) = pack.filter(|p| crate::seal::closed(p)).and_then(|p| crate::seal::seal(&p)) else {
        eprintln!("{}: 服务器要复验这一局，但没能重新生成", w.id);
        return;
    };
    match relay.put_again(&w.battle.fingerprint, w.battle.start, sealed).await {
        Ok(201) => eprintln!("{}: 复验的对局传上去了", w.id),
        r => eprintln!("{}: 复验的对局没传上去: {r:?}", w.id),
    }
}

/// The player's own ship in a log's battle (its first line) when it is a test ship (`Catalog::is_test`); the others'
/// ships do not count. Never on Lesta's server (`Catalog::plays_test_ship`), known by the log's region or the
/// player's account id.
pub fn own_test_ship(head: &Value, catalog: &crate::ships::Catalog) -> Option<String> {
    use crate::game::Region;
    let me = head["battle"]["allies"]["players"].as_array()?.iter().find(|p| p["is_self"] == true)?;
    let lesta = head["battle"]["region"].as_str().and_then(Region::parse) == Some(Region::Ru) || me["account_id"].as_str().and_then(|a| a.parse().ok()).and_then(Region::from_account) == Some(Region::Ru);
    me["ship"]["id"].as_str().filter(|id| !lesta && catalog.is_test(id)).map(str::to_owned)
}

/// The game names a replay `<yyyymmdd_hhmmss>_<ship>_<map>.wowsreplay`, the same stamp as the battle's log.
pub fn find_replay(dirs: &[PathBuf], id: &str) -> Option<PathBuf> {
    let prefix = format!("{id}_");
    dirs.iter().flat_map(|d| std::fs::read_dir(d).into_iter().flatten().flatten()).map(|e| e.path()).find(|p| {
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        name.starts_with(&prefix) && crate::live::replay::is_replay(p)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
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
}
