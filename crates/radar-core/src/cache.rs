//! Players already seen, kept for 7 days under region + lower-case name and persisted as JSON between runs.
//! The cache is a way to fill rows at once, not a source of truth: `radar-cli serve` shows what it has, however
//! old, and fetches those players again during the battle (`Plan::refresh`, `PlayerCache::refreshed`).
use crate::fetch::{CacheHint, ClanInfo, Options, Plan, RawPlayer, Recent, Status};
use crate::game::Region;
use crate::plan_a::Mode;
use anyhow::Result;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Replace the old cache only after its complete successor has been written.
/// Each write has a temp file of its own (process and counter in the name): two writers of one file (the window and
/// serve, one_battle and an import) would otherwise truncate each other's half-written successor.
pub fn replace(path: &Path, bytes: impl AsRef<[u8]>) -> std::io::Result<()> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let pid = std::process::id();
    let (tmp, mut file) = (0..64)
        .find_map(|_| {
            let tmp = path.with_extension(format!("{pid}.{}.tmp", NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
            match std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp) {
                Ok(file) => Some(Ok((tmp, file))),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => None,
                Err(e) => Some(Err(e)),
            }
        })
        .unwrap_or_else(|| Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "临时文件名冲突")))?;
    let written = std::io::Write::write_all(&mut file, bytes.as_ref());
    drop(file);
    let written = written.and_then(|()| std::fs::rename(&tmp, path));
    if written.is_err() {
        let _ = crate::own::remove_file(&tmp);
    }
    written
}

/// One read-merge-write of a cache file at a time in this process (`PlayerCache::merge_save`, `ClanCache::save`).
static FILES: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Older entries are dropped.
pub const KEEP_SECS: u64 = 7 * 24 * 3600;
/// The one-shot CLI cannot update what it has printed, so it fetches anything older than this first.
pub const FRESH_SECS: u64 = 6 * 3600;

#[derive(Serialize, Deserialize)]
struct Entry {
    at: u64,
    /// Which optional sources were fetched, so turning one on refetches.
    karma: bool,
    yuyuko: bool,
    #[serde(default)]
    full: bool,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "CacheHint::deserialize")]
    hint: Option<CacheHint>,
    player: RawPlayer,
}

pub struct PlayerCache {
    path: Option<PathBuf>,
    entries: HashMap<String, Entry>,
    dirty: bool,
}

/// A missing or unreadable file reads as empty.
fn read<T: DeserializeOwned + Default>(path: Option<&PathBuf>) -> T {
    path.and_then(|p| std::fs::read(p).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// Vortex gives the karma with the stats; stats from the public API come without, so it is asked for next time.
fn karma_known(p: &RawPlayer, opts: Options) -> bool {
    opts.karma && (p.karma.is_some() || p.status == Status::Hidden)
}

/// Everything `Mode::Full` asks for is here.
fn full_known(p: &RawPlayer, opts: Options) -> bool {
    opts.mode == Mode::Full && p.clan.is_some() && (p.deep.is_some() || p.status == Status::Hidden)
}

/// The cache can outlive many battles. Do not keep their pack-only evidence in memory.
fn cached_row(p: &RawPlayer) -> RawPlayer {
    RawPlayer { evidence: Default::default(), ..p.clone() }
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn key(region: Region, name: &str) -> String {
    format!("{}:{}", region.code(), name.to_lowercase())
}

impl PlayerCache {
    pub fn load(path: Option<PathBuf>) -> Self {
        Self { entries: read(path.as_ref()), path, dirty: false }
    }

    /// A full hit: younger than `max_age` seconds, and stored with every optional source `opts` asks for.
    fn get(&self, region: Region, name: &str, opts: Options, max_age: u64, at: u64) -> Option<RawPlayer> {
        let e = self.entries.get(&key(region, name))?;
        let fresh = at.saturating_sub(e.at) < max_age;
        (fresh && (e.karma || !opts.karma) && (e.yuyuko || !opts.yuyuko) && (e.full || opts.mode != Mode::Full)).then(|| {
            let mut p = e.player.clone();
            p.evidence = crate::fetch::Evidence::cached("local", at, at.checked_sub(e.at));
            p.evidence.hint = e.hint.unwrap_or_default();
            p
        })
    }

    /// The stats are usable whatever optional sources came with them.
    fn stats(&self, region: Region, name: &str, max_age: u64, at: u64) -> Option<RawPlayer> {
        self.get(region, name, Options::default(), max_age, at)
    }

    /// What the cache already has for this roster and what still has to be fetched: whoever is not there
    /// or was stored `max_age` seconds ago or earlier (0 = everybody). Cached players come with whatever karma / seven-day
    /// stats they were stored with.
    pub fn plan(&self, region: Region, names: &[String], opts: Options, max_age: u64) -> Plan {
        let at = now();
        let (mut players, mut need_stats, mut need_extras) = (Vec::new(), Vec::new(), Vec::new());
        for name in names {
            let hit = self.stats(region, name, max_age, at);
            let p = hit.clone().unwrap_or_else(|| RawPlayer::new(name));
            need_stats.push(hit.is_none() && p.status != Status::Bot);
            // a fresh player's karma comes with the stats; the account id is not known yet, and the fetch settles those without one
            need_extras.push(p.status != Status::Bot && if hit.is_some() { p.account_id.is_some() && self.get(region, name, opts, max_age, at).is_none() } else { opts.yuyuko });
            players.push(p);
        }
        Plan { roster_human: vec![false; players.len()], players, need_stats, need_extras, ship_ids: vec![], bases: vec![] }.marked()
    }

    /// Keeps what was fetched under `plan`. Call it once the stats are in (`extras_done` false: the entries
    /// count as stored without seven-day stats) and again when everything has landed.
    /// Only ready and hidden results are stored; lookup failures retry next time.
    pub fn store(&mut self, region: Region, plan: &Plan, players: &[RawPlayer], opts: Options, extras_done: bool) {
        let at = now();
        for ((p, fresh_stats), fresh_extras) in players.iter().zip(&plan.need_stats).zip(&plan.need_extras) {
            let full = full_known(p, opts);
            if *fresh_stats {
                if matches!(p.status, Status::Ready | Status::Hidden) {
                    self.dirty = true;
                    self.entries.insert(key(region, &p.name), Entry { at, karma: karma_known(p, opts), yuyuko: extras_done && opts.yuyuko, full, hint: p.cache_hint(), player: cached_row(p) });
                }
            } else if *fresh_extras && extras_done {
                // stats from the cache: the entry keeps its age
                if let Some(e) = self.entries.get_mut(&key(region, &p.name)) {
                    self.dirty = true;
                    (e.karma, e.yuyuko, e.full, e.player) = (e.karma || opts.karma, e.yuyuko || opts.yuyuko, e.full || full, cached_row(p));
                    e.hint = p.cache_hint();
                }
            }
        }
    }

    /// A cached player was fetched again and `RawPlayer::refresh` took the answer: the entry gets it too, and with new
    /// `stats` a new age. A failed lookup never comes here, so it leaves the entry as it was.
    pub fn refreshed(&mut self, region: Region, p: &RawPlayer, opts: Options, stats: bool) {
        let new = stats && matches!(p.status, Status::Ready | Status::Hidden);
        let e = if new { self.entries.entry(key(region, &p.name)).or_insert_with(|| Entry { at: now(), karma: false, yuyuko: false, full: false, hint: None, player: cached_row(p) }) } else if let Some(e) = self.entries.get_mut(&key(region, &p.name)) { e } else { return };
        if stats {
            e.at = now();
            e.karma |= karma_known(p, opts);
        }
        e.full |= full_known(p, opts);
        e.player = cached_row(p);
        e.hint = p.cache_hint();
        self.dirty = true;
    }

    /// The entry counts as fetched `secs` ago: a record from the shared cache lives no longer here than there.
    pub fn backdate(&mut self, region: Region, name: &str, secs: u64) {
        if let Some(e) = self.entries.get_mut(&key(region, name)) {
            e.at = e.at.min(now().saturating_sub(secs));
            self.dirty = true;
        }
    }

    /// `save`, after taking in what another writer saved since this was loaded (an entry newer there than here): a
    /// battle and the replay import keep the same file, through the same `.tmp`, one at a time.
    pub fn merge_save(&mut self) -> Result<()> {
        let _one = FILES.lock().unwrap_or_else(|e| e.into_inner());
        let saved: HashMap<String, Entry> = read(self.path.as_ref());
        for (k, e) in saved {
            if self.entries.get(&k).is_none_or(|mine| mine.at < e.at) {
                self.entries.insert(k, e);
            }
        }
        self.save()
    }

    pub fn save(&mut self) -> Result<()> {
        let at = now();
        let before = self.entries.len();
        self.entries.retain(|_, e| at.saturating_sub(e.at) < KEEP_SECS);
        self.dirty |= self.entries.len() != before;
        let Some(path) = self.path.as_ref().filter(|_| self.dirty) else { return Ok(()) };
        replace(path, serde_json::to_vec(&self.entries)?)?;
        self.dirty = false;
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
struct ClanEntry {
    at: u64,
    info: ClanInfo,
}

/// Clan ladder metadata cached for 7 days under region + clan_id (`clans.json`), matching `PlayerCache`'s TTL.
pub struct ClanCache {
    path: Option<PathBuf>,
    entries: HashMap<String, ClanEntry>,
}

fn clan_key(region: Region, clan_id: i64) -> String {
    format!("{}:{clan_id}", region.code())
}

impl ClanCache {
    pub fn load(path: Option<PathBuf>) -> Self {
        Self { entries: read(path.as_ref()), path }
    }

    pub fn get(&self, region: Region, clan_id: i64) -> Option<ClanInfo> {
        let e = self.entries.get(&clan_key(region, clan_id))?;
        (now().saturating_sub(e.at) < KEEP_SECS).then(|| e.info.clone())
    }

    pub fn insert(&mut self, region: Region, info: ClanInfo) {
        self.insert_aged(region, info, 0);
    }

    /// As fetched `secs` ago (the shared cache's age).
    pub fn insert_aged(&mut self, region: Region, info: ClanInfo, secs: u64) {
        self.entries.insert(clan_key(region, info.clan_id), ClanEntry { at: now().saturating_sub(secs), info });
    }

    pub fn save(&mut self) -> Result<()> {
        let at = now();
        self.entries.retain(|_, e| at.saturating_sub(e.at) < KEEP_SECS);
        let Some(path) = &self.path else { return Ok(()) };
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).ok();
        }
        // what a battle or the import saved meanwhile stays (both keep clans.json)
        let _one = FILES.lock().unwrap_or_else(|e| e.into_inner());
        let saved: HashMap<String, ClanEntry> = read(Some(path));
        for (k, e) in saved.into_iter().filter(|(_, e)| at.saturating_sub(e.at) < KEEP_SECS) {
            if self.entries.get(&k).is_none_or(|mine| mine.at < e.at) {
                self.entries.insert(k, e);
            }
        }
        replace(path, serde_json::to_vec(&self.entries)?)?;
        Ok(())
    }
}

/// Yuyuko's seven-day stats change once a day: asked for when the user opens a player, kept a day (`recent7.json`)
/// (user, 2026-12-16: "七天战绩几小时内查过的对局中就别重查了，每天才更新一次吧"；"点开才查").
pub const SEVEN_DAYS_SECS: u64 = 24 * 3600;

#[derive(Serialize, Deserialize)]
struct SevenEntry {
    at: u64,
    /// None: Yuyuko answered, with no random battles in the last seven days.
    recent: Option<Recent>,
}

/// One read-modify-write of `recent7.json` at a time: rows opened together ask from threads of their own.
static SEVEN_FILE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// A player's seven-day stats from `path` when asked for less than a day ago, otherwise from `ask`, whose answer is
/// kept there; a failed `ask` keeps nothing, so the next opening asks again.
pub fn seven_days(path: &Path, region: Region, id: &str, ask: impl FnOnce() -> Result<Option<Recent>>) -> Result<Option<Recent>> {
    let key = format!("{}:{id}", region.code());
    let held = || SEVEN_FILE.lock().unwrap_or_else(|e| e.into_inner());
    let read_all = || read::<HashMap<String, SevenEntry>>(Some(&path.to_path_buf()));
    {
        let _held = held();
        if let Some(e) = read_all().remove(&key).filter(|e| now().saturating_sub(e.at) < SEVEN_DAYS_SECS) {
            return Ok(e.recent);
        }
    }
    let recent = ask()?; // the lock is not held over the request: Yuyuko takes up to a minute at times
    let _held = held();
    let mut all = read_all();
    let at = now();
    all.retain(|_, e| at.saturating_sub(e.at) < SEVEN_DAYS_SECS);
    all.insert(key, SevenEntry { at, recent: recent.clone() });
    replace(path, serde_json::to_vec(&all)?)?;
    Ok(recent)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fetch::{Combat, DeepStats, PlayerClan, Recent, Update};

    fn player(name: &str) -> RawPlayer {
        RawPlayer { account_id: Some("1".into()), status: Status::Ready, ..RawPlayer::new(name) }
    }

    /// `path` held open with no sharing: nothing can be moved in its place until the handle goes.
    #[cfg(windows)]
    fn held(path: &Path) -> std::fs::File {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::File::options().read(true).share_mode(0).open(path).unwrap()
    }

    #[cfg(windows)]
    #[test]
    fn a_failed_write_keeps_the_previous_file() {
        let dir = std::env::temp_dir().join(format!("potato-cache-replace-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("old.json");
        std::fs::write(&file, "old").unwrap();
        let hold = held(&file);
        assert!(replace(&file, "new").is_err());
        drop(hold);
        assert_eq!(std::fs::read(&file).unwrap(), b"old");
        // and no temp file left behind
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        replace(&file, "new").unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"new");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn unchanged_players_are_not_written_again() {
        let dir = std::env::temp_dir().join(format!("potato-clean-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("players.json");
        std::fs::write(&path, "{}").unwrap();
        let mut c = PlayerCache::load(Some(path.clone()));
        let hold = held(&path);
        c.save().unwrap();
        let plan = c.plan(Region::Asia, &["abc".into()], Options::default(), KEEP_SECS);
        c.store(Region::Asia, &plan, &[player("abc")], Options::default(), true);
        assert!(c.save().is_err());
        drop(hold);
        c.save().unwrap();
        assert!(PlayerCache::load(Some(path)).stats(Region::Asia, "abc", KEEP_SECS, now()).is_some());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn research_cache_age_is_not_a_claim_about_the_original_api_or_fields() {
        let mut c = PlayerCache::load(None);
        let catalog = crate::ships::Catalog::load(None);
        c.entries.insert(key(Region::Asia, "Abc"), Entry { at: 1_000, karma: false, yuyuko: false, full: false, hint: None, player: player("Abc") });
        let hit = |t| c.stats(Region::Asia, "abc", KEEP_SECS, t).unwrap().research("99", &catalog);
        let p = hit(1_035);
        assert_eq!(p["source"], "local");
        assert_eq!(p["fetched_at"], 1_000);
        assert_eq!(p["received_at"], 1_035);
        assert_eq!(p["cache_age"], 35);
        assert_eq!(p["pvp"]["battles"], 0);
        assert!(p["pvp"]["missing_mask"].is_null());
        assert!(p["ship"].is_null());
        assert!(hit(999)["cache_age"].is_null());
        let mut p = player("Abc");
        p.evidence = crate::fetch::Evidence::cached("relay", 1_000, Some(5));
        c.refreshed(Region::Asia, &p, Options::default(), true);
        assert!(c.entries[&key(Region::Asia, "Abc")].player.research("99", &catalog)["source"].is_null());
    }

    #[test]
    fn research_cache_roundtrips_only_the_hint_and_ignores_bad_metadata() {
        use serde_json::json;
        let mut c = PlayerCache::load(None);
        let catalog = crate::ships::Catalog::load(None);
        let fresh = player("A");
        let mut entry = json!({"at":1700002000,"player":fresh,"full":false,"karma":false,"yuyuko":false,
            "hint":{"source":"wg","at":1700001000,"times":[1700000000,1700000010],"ship_at":1700001009,
                "ship_id":99,"ship_times":[null,null],"pvp":[12,0],"solo":[31,0],
                "deep":{"kind":"account","source":"wg","times":[1700000000,1700000010],
                    "fetched_at":1700001000,"default_mask":3,"capped_mask":0},
                "raw_data":"private"}});
        let record: Entry = serde_json::from_value(entry.clone()).unwrap();
        let saved = serde_json::to_string(&record).unwrap();
        assert!(!saved.contains("private"));
        c.entries.insert(key(Region::Asia,"A"),serde_json::from_str(&saved).unwrap());
        let hit = c.stats(Region::Asia,"A",KEEP_SECS,1700002005).unwrap().research("99",&catalog);
        assert_eq!(hit["pvp"]["missing_mask"],12);
        assert_eq!(hit["origin_source"],"wg");
        assert_eq!(hit["original_fetched_at"],1700001000);
        assert_eq!(hit["ship_fetched_at"],1700001009);
        assert_eq!(hit["account_updated_at"],1700000000);
        assert_eq!(hit["last_battle_time"],1700000010);
        assert_eq!(hit["fetched_at"],1700002000);
        for (k,invalid) in [("source",json!("secret")),("at",json!(u64::MAX)),("pvp",json!([1,1])),("times",json!([0,1])),("deep",json!(false))] {
            let mut broken = entry.clone();
            broken["hint"][k]=invalid;
            let read: Entry = serde_json::from_value(broken).unwrap();
            assert_eq!(read.player.status, Status::Ready);
            assert!(read.hint.is_none());
        }
        entry.as_object_mut().unwrap().remove("hint");
        assert!(serde_json::from_value::<Entry>(entry).unwrap().hint.is_none());
    }

    #[test]
    fn ttl_and_options() {
        let mut c = PlayerCache::load(None);
        c.entries.insert(key(Region::Asia, "Abc"), Entry { at: 1_000, karma: false, yuyuko: true, full: false, hint: None, player: player("Abc") });
        let opts = Options { karma: false, yuyuko: true, mode: Mode::NoApi };
        assert!(c.get(Region::Asia, "abc", opts, KEEP_SECS, 1_000 + KEEP_SECS - 1).is_some());
        assert!(c.get(Region::Asia, "abc", opts, KEEP_SECS, 1_000 + KEEP_SECS).is_none());
        assert!(c.get(Region::Eu, "abc", opts, KEEP_SECS, 1_001).is_none());
        // karma was not fetched for this entry, so asking for it misses
        assert!(c.get(Region::Asia, "abc", Options { karma: true, yuyuko: true, mode: Mode::NoApi }, KEEP_SECS, 1_001).is_none());
    }

    #[test]
    fn caches_written_with_clan_tags_still_load() {
        let mut entry = serde_json::to_value(Entry { at: 1, karma: true, yuyuko: true, full: false, hint: None, player: player("Abc") }).unwrap();
        entry["player"]["clan_tag"] = "HOOD".into();
        assert_eq!(serde_json::from_value::<Entry>(entry).unwrap().player.name, "Abc");
    }

    #[test]
    fn plan_asks_only_for_what_the_cache_lacks() {
        let mut c = PlayerCache::load(None);
        let both = Options { karma: true, yuyuko: true, mode: Mode::NoApi };
        let names: Vec<String> = ["Abc", "New", ":Bot:"].map(String::from).into();
        // Abc was stored when its stats landed, before karma and seven-day stats did
        c.entries.insert(key(Region::Asia, "Abc"), Entry { at: now(), karma: false, yuyuko: false, full: false, hint: None, player: player("Abc") });

        let plan = c.plan(Region::Asia, &names, both, KEEP_SECS);
        assert_eq!((plan.need_stats.as_slice(), plan.need_extras.as_slice()), (&[false, true, false][..], &[true, true, false][..]));
        assert_eq!(plan.players.iter().map(|p| p.pending.join("+")).collect::<Vec<_>>(), ["extras", "stats+extras", ""]);
        assert_eq!(c.plan(Region::Asia, &names, Options::default(), KEEP_SECS).need_extras, [false, false, false]); // nothing asked for
        assert_eq!(c.plan(Region::Asia, &names, both, 0).need_stats, [true, true, false]); // --force
        assert_eq!(c.plan(Region::Asia, &names, Options { karma: true, yuyuko: false, mode: Mode::NoApi }, KEEP_SECS).need_extras, [true, false, false]); // New's karma comes with the stats

        // the fetch: New's stats and karma land, Abc's karma lookup fails (stored as fetched: a dash, no retry storm)
        let mut players = plan.players.clone();
        players[1].apply(Update::Stats(RawPlayer { karma: Some(5), ..player("New") }));
        c.store(Region::Asia, &plan, &players, both, false);
        assert_eq!(c.plan(Region::Asia, &names, both, KEEP_SECS).need_stats, [false, false, false]);
        assert_eq!(c.plan(Region::Asia, &names, both, KEEP_SECS).need_extras, [true, true, false]);
        players[1].apply(Update::Extras(None, None));
        players[0].apply(Update::Extras(None, None));
        c.store(Region::Asia, &plan, &players, both, true);
        let again = c.plan(Region::Asia, &names, both, KEEP_SECS);
        assert_eq!((again.need_stats.as_slice(), again.need_extras.as_slice()), (&[false, false, false][..], &[false, false, false][..]));
        assert_eq!(again.players[1].karma, Some(5));

        // stats that came from the public API have no karma: asked for next time
        let karma = Options { karma: true, yuyuko: false, mode: Mode::NoApi };
        players[1].karma = None;
        c.store(Region::Asia, &plan, &players, karma, true);
        assert_eq!(c.plan(Region::Asia, &names, karma, KEEP_SECS).need_extras, [false, true, false]);
    }

    #[test]
    fn seven_day_stats_are_asked_for_once_a_day() {
        let dir = std::env::temp_dir().join(format!("radar-seven-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("recent7.json");
        let _ = std::fs::remove_file(&path);
        let recent = |battles| Some(Recent { days: 1, battles, win_rate: 50.0, avg_damage: 1.0, pr: None });
        let asked = std::cell::Cell::new(0);
        let ask = |answer: Result<Option<Recent>>| {
            asked.set(asked.get() + 1);
            answer
        };
        // a failure keeps nothing; an answer, "no battles" too, is kept and given without asking
        assert!(seven_days(&path, Region::Asia, "1", || ask(Err(anyhow::anyhow!("超时")))).is_err());
        assert_eq!(seven_days(&path, Region::Asia, "1", || ask(Ok(recent(5)))).unwrap().unwrap().battles, 5);
        assert_eq!(seven_days(&path, Region::Asia, "1", || ask(Ok(recent(9)))).unwrap().unwrap().battles, 5);
        assert!(seven_days(&path, Region::Asia, "2", || ask(Ok(None))).unwrap().is_none());
        assert!(seven_days(&path, Region::Asia, "2", || ask(Ok(recent(3)))).unwrap().is_none());
        assert_eq!(asked.get(), 3);
        // the same id on another server is somebody else; a day-old answer is asked for again
        assert_eq!(seven_days(&path, Region::Eu, "1", || ask(Ok(recent(7)))).unwrap().unwrap().battles, 7);
        let mut all: HashMap<String, SevenEntry> = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        all.get_mut("asia:1").unwrap().at -= SEVEN_DAYS_SECS;
        std::fs::write(&path, serde_json::to_vec(&all).unwrap()).unwrap();
        assert_eq!(seven_days(&path, Region::Asia, "1", || ask(Ok(recent(8)))).unwrap().unwrap().battles, 8);
        assert_eq!(asked.get(), 5);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn old_entries_are_shown_at_once_and_refreshed() {
        const DAY: u64 = 24 * 3600;
        let on = Options { karma: true, yuyuko: true, mode: Mode::NoApi };
        let fought = |battles| Combat { battles, ..Default::default() };
        let recent = |battles| Recent { days: 1, battles, win_rate: 50.0, avg_damage: 1.0, pr: None };
        let names: Vec<String> = ["Old", "Expired", "New", ":Bot:"].map(String::from).into();
        let mut c = PlayerCache::load(None);
        for (name, days) in [("Old", 3), ("Expired", 8)] {
            let p = RawPlayer { overall: fought(10), karma: Some(5), recent: Some(recent(2)), ..player(name) };
            c.entries.insert(key(Region::Asia, name), Entry { at: now() - days * DAY, karma: true, yuyuko: true, full: false, hint: None, player: p });
        }

        // the three-day-old row is there, waits for nothing, and is the only one asked for again afterwards
        let plan = c.plan(Region::Asia, &names, on, KEEP_SECS);
        assert_eq!(plan.need_stats, [false, true, true, false]);
        assert!(plan.players[0].overall.battles == 10 && plan.players[0].pending.is_empty());
        let refresh = plan.refresh(on).expect("a cached player to refresh");
        assert_eq!((refresh.need_stats.as_slice(), refresh.need_extras.as_slice()), (&[true, false, false, false][..], &[true, false, false, false][..]));
        assert!(refresh.players.iter().all(|p| p.pending.is_empty()));
        assert_eq!(plan.refresh(Options::default()).unwrap().need_extras, [false; 4]); // the switch is off
        // the one-shot CLI has no afterwards: it fetches the row first
        assert!(c.plan(Region::Asia, &names, on, FRESH_SECS).need_stats[0]);

        // the lookup fails: neither the row nor the entry changes
        let (mut row, entry) = (plan.players[0].clone(), key(Region::Asia, "Old"));
        assert!(!row.refresh(Update::Stats(RawPlayer { transient: true, error: Some("超时".into()), ..RawPlayer::new("Old") })));
        assert!(!row.refresh(Update::Extras(None, None)));
        assert_eq!((row.status, row.overall.battles, row.karma, row.recent.as_ref().unwrap().battles), (Status::Ready, 10, Some(5), 2));
        assert!(row.error.is_none() && !row.transient && now() - c.entries[&entry].at >= 3 * DAY);

        // seven-day stats land first (the entry keeps its age), then the stats
        assert!(row.refresh(Update::Extras(None, Some(Some(recent(7))))));
        c.refreshed(Region::Asia, &row, on, false);
        assert!(c.entries[&entry].player.recent.as_ref().unwrap().battles == 7 && now() - c.entries[&entry].at >= 3 * DAY);
        assert!(row.refresh(Update::Stats(RawPlayer { overall: fought(11), ..player("Old") }))); // from the public API: no karma
        c.refreshed(Region::Asia, &row, on, true);
        assert_eq!((row.overall.battles, row.karma, row.recent.as_ref().unwrap().battles), (11, Some(5), 7));
        let e = &c.entries[&entry];
        assert!(now() - e.at < 60 && e.player.overall.battles == 11 && e.karma && e.yuyuko);

        // the profile went private, and there are no battles in the last seven days any more: both are answers
        assert!(row.refresh(Update::Stats(RawPlayer { status: Status::Hidden, ..RawPlayer::new("Old") })));
        assert!(row.refresh(Update::Extras(None, Some(None))));
        assert!(row.status == Status::Hidden && row.overall.battles == 0 && row.karma.is_none() && row.recent.is_none());

        c.save().unwrap();
        assert!(c.entries.contains_key(&entry) && !c.entries.contains_key(&key(Region::Asia, "Expired")));
    }

    #[test]
    fn full_mode_upgrades_noapi_cache_and_clan_cache_roundtrips() {
        let mut c = PlayerCache::load(None);
        c.entries.insert(key(Region::Asia, "Abc"), Entry { at: now(), karma: true, yuyuko: true, full: false, hint: None, player: player("Abc") });
        let full = Options { karma: true, yuyuko: true, mode: Mode::Full };
        let names = ["Abc".to_string()];
        let plan = c.plan(Region::Asia, &names, full, KEEP_SECS);
        assert_eq!((plan.need_stats[0], plan.need_extras[0]), (false, true));
        let mut players = plan.players.clone();
        players[0].apply(Update::ExtrasFull {
            deep_refresh: None,
            karma: None,
            recent: None,
            deep: Some(DeepStats { has_pvp: true, pvp_battles: 10, ..Default::default() }),
            clan: Some(PlayerClan { clan_id: Some(42), tag: Some("TAG".into()), role: Some("private".into()), joined_at: Some(1_700_000_000) }),
        });
        c.store(Region::Asia, &plan, &players, full, true);
        let upgraded = c.plan(Region::Asia, &names, full, KEEP_SECS);
        assert_eq!((upgraded.need_stats[0], upgraded.need_extras[0]), (false, false));

        let dir = std::env::temp_dir().join(format!("potato-radar-clan-cache-{}", std::process::id()));
        let path = dir.join("clans.json");
        let _ = std::fs::remove_dir_all(&dir);
        let mut cc = ClanCache::load(Some(path.clone()));
        cc.insert(Region::Asia, ClanInfo { clan_id: 2000000001, tag: Some("TAG01".into()), league: Some(4), division: Some(2), public_rating: Some(1100.0), max_league: Some(4), max_division: Some(2), max_public_rating: Some(1100.0) });
        cc.save().unwrap();
        let reloaded = ClanCache::load(Some(path));
        assert_eq!(reloaded.get(Region::Asia, 2000000001).unwrap().tag.as_deref(), Some("TAG01"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
