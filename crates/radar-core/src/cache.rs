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

impl Entry {
    /// Same-timestamp merge: preserves optional fields and flags upgraded on disk without changing `at`
    /// (e.g. `one_battle::keep` upgrading `karma`/`yuyuko`/`full`/`deep`/`clan`/`recent`/deep `hint`).
    fn merge_same_at(&mut self, other: Self) {
        if self.player.account_id != other.player.account_id || self.player.status != other.player.status {
            return;
        }
        self.karma |= other.karma;
        self.yuyuko |= other.yuyuko;
        self.full |= other.full;
        if self.player.karma.is_none() {
            self.player.karma = other.player.karma;
        }
        if self.player.recent.is_none() {
            self.player.recent = other.player.recent;
        }
        let took_deep = self.player.deep.is_none() && other.player.deep.is_some();
        if took_deep {
            self.player.deep = other.player.deep;
            if self.player.status == Status::Ready {
                CacheHint::adopt_deep(&mut self.hint, other.hint);
            }
        }
        if self.player.clan.is_none() {
            self.player.clan = other.player.clan;
        }
    }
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

use crate::arena::is_streamer_alias;

impl PlayerCache {
    pub fn load(path: Option<PathBuf>) -> Self {
        Self { entries: read(path.as_ref()), path, dirty: false }
    }

    /// A full hit: younger than `max_age` seconds, and stored with every optional source `opts` asks for.
    fn get(&self, region: Region, name: &str, opts: Options, max_age: u64, at: u64) -> Option<RawPlayer> {
        if is_streamer_alias(name) {
            return None;
        }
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
        self.plan_for(names, opts, max_age, |_| Some((region, None)))
    }

    // Resolve a verified identity before reading the cache. Plan::know must never relabel somebody else's stats.
    fn plan_for(&self, names: &[String], opts: Options, max_age: u64, identity: impl Fn(&str) -> Option<(Region, Option<i64>)>) -> Plan {
        let at = now();
        let (mut players, mut need_stats, mut need_extras) = (Vec::new(), Vec::new(), Vec::new());
        for name in names {
            let hit = identity(name).and_then(|(region, id)| {
                let p = self.stats(region, name, max_age, at)?;
                if id.is_some() && p.account_id.as_deref().and_then(|s| s.parse().ok()) != id {
                    return None;
                }
                let extras = p.account_id.is_some() && self.get(region, name, opts, max_age, at).is_none();
                Some((p, extras))
            });
            let missing = hit.is_none();
            let (p, extras) = hit.unwrap_or_else(|| (RawPlayer::new(name), opts.yuyuko));
            need_stats.push(missing && p.status != Status::Bot);
            // a fresh player's karma comes with the stats; the account id is not known yet, and the fetch settles those without one
            need_extras.push(p.status != Status::Bot && extras);
            players.push(p);
        }
        Plan { roster_human: vec![false; players.len()], players, need_stats, need_extras, ship_ids: vec![], bases: vec![] }.marked()
    }

    /// A CN name can change hands. Check each cached row before know() supplies the replay's id.
    pub fn roster_plan(&self, region: Region, arena: &crate::arena::Arena, opts: Options, ids: &HashMap<String, crate::live::replay::RosterAccount>) -> Plan {
        self.roster_plan_at(region, arena, opts, ids, KEEP_SECS)
    }

    fn roster_plan_at(&self, region: Region, arena: &crate::arena::Arena, opts: Options, ids: &HashMap<String, crate::live::replay::RosterAccount>, max_age: u64) -> Plan {
        let names: Vec<_> = arena.vehicles.iter().map(|v| v.name.clone()).collect();
        let cw = arena.clan() && !arena.lesta() && region != Region::Cn;
        let mut plan = self.plan_for(&names, opts, max_age, |name| {
            let id = ids.get(name).and_then(|entry| entry.human);
            if cw {
                Some((Region::from_account(id?).filter(|r| r.is_wg())?, id))
            } else if region.is_wg() {
                if let Some(real) = id.and_then(|i| Region::from_account(i).filter(|r| r.is_wg())) {
                    Some((real, id))
                } else {
                    Some((region, None))
                }
            } else {
                Some((region, if region == Region::Cn { id } else { None }))
            }
        });
        if cw || region == Region::Cn || region.is_wg() {
            for (p, name) in plan.players.iter_mut().zip(names) {
                p.name = name;
            }
        }
        plan.know(arena, ids);
        plan.mark_bots(arena);
        plan.marked()
    }

    /// During live CN play an empty roster can still be replaced. Leave the rows recoverable.
    /// A finished replay has no later roster to wait for and keeps the existing name fallback.
    pub fn live_plan(&self, region: Region, arena: &crate::arena::Arena, opts: Options, ids: &HashMap<String, crate::live::replay::RosterAccount>) -> Plan {
        self.live_plan_with_age(region, arena, opts, ids, KEEP_SECS)
    }

    pub fn live_plan_with_age(&self, region: Region, arena: &crate::arena::Arena, opts: Options, ids: &HashMap<String, crate::live::replay::RosterAccount>, max_age: u64) -> Plan {
        if region == Region::Cn && ids.is_empty() {
            return Self::load(None).roster_plan(region, arena, opts, ids);
        }
        self.roster_plan_at(region, arena, opts, ids, max_age)
    }

    /// Keeps what was fetched under `plan`. Call it once the stats are in (`extras_done` false: the entries
    /// count as stored without seven-day stats) and again when everything has landed.
    /// Only ready and hidden results are stored; lookup failures retry next time.
    pub fn store(&mut self, region: Region, plan: &Plan, players: &[RawPlayer], opts: Options, extras_done: bool) {
        self.store_by(plan, players, opts, extras_done, |p| if region.is_wg() { p.wg_region().or(Some(region)) } else { Some(region) });
    }

    pub fn store_wg_clan(&mut self, plan: &Plan, players: &[RawPlayer], opts: Options, extras_done: bool) {
        self.store_by(plan, players, opts, extras_done, RawPlayer::wg_region);
    }

    fn store_by(&mut self, plan: &Plan, players: &[RawPlayer], opts: Options, extras_done: bool, realm: impl Fn(&RawPlayer) -> Option<Region>) {
        let at = now();
        for ((p, fresh_stats), fresh_extras) in players.iter().zip(&plan.need_stats).zip(&plan.need_extras) {
            if is_streamer_alias(&p.name) {
                continue;
            }
            let Some(region) = realm(p) else { continue };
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
        if is_streamer_alias(&p.name) {
            return;
        }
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

    /// `save`, after taking in what another writer saved since this was loaded (an entry newer there than here, or
    /// same-timestamp extras upgraded in place): a battle and the replay import keep the same file, through the same
    /// `.tmp`, one at a time.
    pub fn merge_save(&mut self) -> Result<()> {
        let _one = FILES.lock().unwrap_or_else(|e| e.into_inner());
        let saved: HashMap<String, Entry> = read(self.path.as_ref());
        for (k, e) in saved {
            match self.entries.get_mut(&k) {
                None => {
                    self.entries.insert(k, e);
                }
                Some(mine) if mine.at < e.at => *mine = e,
                Some(mine) if mine.at == e.at => mine.merge_same_at(e),
                Some(_) => {}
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

pub const SHIP_MODES_SECS: u64 = 3600;

#[derive(Serialize, Deserialize)]
struct ShipModesEntry {
    at: u64,
    modes: crate::fetch::ShipModes,
}

static SHIP_MODES_FILE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Per-ship division modes cached per `(region, account_id, ship_id)` in `ship_modes.json`.
pub fn ship_modes(
    path: &Path,
    region: Region,
    id: &str,
    ship_id: &str,
    ask: impl FnOnce() -> Result<crate::fetch::ShipModes>,
) -> Result<crate::fetch::ShipModes> {
    let key = format!("{}:{id}:{ship_id}", region.code());
    let held = || SHIP_MODES_FILE.lock().unwrap_or_else(|e| e.into_inner());
    let read_all = || read::<HashMap<String, ShipModesEntry>>(Some(&path.to_path_buf()));
    {
        let _held = held();
        if let Some(e) = read_all().remove(&key).filter(|e| now().saturating_sub(e.at) < SHIP_MODES_SECS) {
            return Ok(e.modes);
        }
    }
    let modes = ask()?;
    let _held = held();
    let mut all = read_all();
    let at = now();
    all.retain(|_, e| at.saturating_sub(e.at) < SHIP_MODES_SECS);
    all.insert(key, ShipModesEntry { at, modes: modes.clone() });
    replace(path, serde_json::to_vec(&all)?)?;
    Ok(modes)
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
    #[ignore = "release gate p20-9"]
    fn audit_p20_clan_roster_never_inherits_a_home_namesake() {
        let mut cache = PlayerCache::load(None);
        let arena = crate::arena::parse_arena_bytes(br#"{"matchGroup":"clan","vehicles":[{"id":1,"name":"A","shipId":5,"relation":0},{"id":2,"name":"B","shipId":6,"relation":2}]}"#).unwrap();
        let opts = Options::default();
        let old = cache.plan(Region::Asia, &["B".into()], opts, 0);
        let mut wrong = player("B");
        wrong.account_id = Some("2000000002".into());
        wrong.overall.battles = 999;
        cache.store(Region::Asia, &old, &[wrong], opts, true);
        let roster = |id| crate::live::replay::RosterAccount { human: Some(id), has_bot: false };
        let ids = HashMap::from([("A".into(), roster(2000000001)), ("B".into(), roster(500000003))]);
        let plan = cache.live_plan(Region::Asia, &arena, opts, &ids);
        assert_eq!(plan.players[1].account_id.as_deref(), Some("500000003"));
        assert_eq!(plan.players[1].overall.battles, 0);
        assert!(plan.need_stats[1]);
    }

    #[test]
    fn cn_roster_cache_checks_the_account_before_reusing_each_row() {
        let mut cache = PlayerCache::load(None);
        let arena = crate::arena::parse_arena_bytes(br#"{"vehicles":[{"id":1,"name":"A","shipId":5,"relation":0},{"id":2,"name":"B","shipId":6,"relation":2}]}"#).unwrap();
        let opts = Options::default();
        let old = cache.plan(Region::Cn, &["A".into(), "b".into()], opts, 0);
        let mut rows = [player("A"), player("b")];
        rows[0].account_id = Some("7000000002".into());
        rows[0].status = Status::Hidden;
        rows[1].account_id = Some("7000000003".into());
        cache.store(Region::Cn, &old, &rows, opts, true);
        let waiting = cache.live_plan(Region::Cn, &arena, opts, &HashMap::new());
        assert!(waiting.players.iter().all(|p| p.account_id.is_none() && p.status == Status::Unavailable),
            "a cached namesake cannot block recovery before the CN ids arrive");
        let roster = |id| crate::live::replay::RosterAccount { human: Some(id), has_bot: false };
        let ids = HashMap::from([("A".into(), roster(7000000001)), ("B".into(), roster(7000000003))]);
        let plan = cache.roster_plan(Region::Cn, &arena, opts, &ids);
        assert_eq!(plan.need_stats, [true, false]);
        assert_eq!(plan.players[0].status, Status::Unavailable);
        assert_eq!(plan.players[0].account_id.as_deref(), Some("7000000001"));
        assert_eq!(plan.players[1].name, "B");
        assert_eq!(plan.players[1].status, Status::Ready);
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
        let recent = |battles| Some(Recent { days: 1, battles, win_rate: 50.0, avg_damage: 1.0, pr: None, ..Default::default() });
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
        let recent = |battles| Recent { days: 1, battles, win_rate: 50.0, avg_damage: 1.0, pr: None, ..Default::default() };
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

    #[test]
    fn streamer_alias_is_never_stored_or_reused_in_name_cache() {
        let mut c = PlayerCache::load(None);
        let opts = Options::default();
        let names = ["Player_000".to_string(), "Player_02".to_string()];
        let plan = c.plan(Region::Cn, &names, opts, KEEP_SECS);
        let fetched = vec![
            RawPlayer { account_id: Some("7000000001".into()), status: Status::Ready, ..RawPlayer::new("Player_000") },
            RawPlayer { account_id: Some("7000000002".into()), status: Status::Ready, ..RawPlayer::new("Player_02") },
        ];
        c.store(Region::Cn, &plan, &fetched, opts, true);
        c.refreshed(Region::Cn, &fetched[0], opts, true);
        let next = c.plan(Region::Cn, &names, opts, KEEP_SECS);
        // 3-digit StreamerMode alias never sticks across battles; normal 2-digit nickname still caches
        assert!(next.need_stats[0] && next.players[0].account_id.is_none());
        assert!(!next.need_stats[1] && next.players[1].account_id.as_deref() == Some("7000000002"));
    }

    #[test]
    fn merge_save_preserves_same_timestamp_extras_from_disk() {
        use serde_json::json;
        let dir = std::env::temp_dir().join(format!("potato-cache-merge-same-at-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("players.json");
        let catalog = crate::ships::Catalog::load(None);
        let at = now();

        let base_hint = |with_deep: bool| {
            let mut h = json!({
                "source": "wg",
                "at": 1_700_001_000,
                "times": [1_700_000_000, 1_700_000_010],
                "ship_times": [null, null],
                "pvp": [0, 0],
                "solo": [0, 0]
            });
            if with_deep {
                h["deep"] = json!({
                    "kind": "refresh",
                    "source": "wg",
                    "times": [1_700_000_000, 1_700_000_010],
                    "fetched_at": 1_700_001_050,
                    "default_mask": 0,
                    "capped_mask": 0
                });
            }
            h
        };

        // Initial disk state at timestamp `at`:
        // - "Abc": base stats with source hint, no extras/full yet
        // - "NoHint": base stats with no hint yet
        // - "KeepMine": already has recent(2), will be upgraded to recent(9) in memory while disk still has recent(2)
        // - "Split": memory upgrades karma, disk upgrades full (deep+clan)
        // - "DiffAcc": same timestamp, different account_id (must not cross-merge)
        let recent = |battles| Recent { days: 7, battles, win_rate: 55.0, avg_damage: 50_000.0, pr: Some(1500.0), ..Default::default() };
        let initial = json!({
            key(Region::Asia, "Abc"): {
                "at": at, "karma": false, "yuyuko": false, "full": false,
                "hint": base_hint(false),
                "player": player("Abc")
            },
            key(Region::Asia, "NoHint"): {
                "at": at, "karma": false, "yuyuko": false, "full": false,
                "player": RawPlayer { account_id: Some("2".into()), ..player("NoHint") }
            },
            key(Region::Asia, "KeepMine"): {
                "at": at, "karma": true, "yuyuko": true, "full": false,
                "player": RawPlayer { account_id: Some("3".into()), recent: Some(recent(2)), ..player("KeepMine") }
            },
            key(Region::Asia, "Split"): {
                "at": at, "karma": false, "yuyuko": false, "full": false,
                "player": RawPlayer { account_id: Some("4".into()), ..player("Split") }
            },
            key(Region::Asia, "DiffAcc"): {
                "at": at, "karma": false, "yuyuko": false, "full": false,
                "player": RawPlayer { account_id: Some("5".into()), ..player("DiffAcc") }
            },
        });
        std::fs::write(&path, serde_json::to_vec(&initial).unwrap()).unwrap();

        // Stale writer (like import's shared_cache) loads before concurrent live-battle upgrades.
        let mut stale = PlayerCache::load(Some(path.clone()));
        stale.entries.get_mut(&key(Region::Asia, "KeepMine")).unwrap().player.recent = Some(recent(9));
        {
            let split = stale.entries.get_mut(&key(Region::Asia, "Split")).unwrap();
            split.karma = true;
            split.player.karma = Some(11);
        }
        // Store a new player so `stale.dirty` is true and `merge_save()` writes to disk.
        let other_plan = stale.plan(Region::Asia, &["Other".into()], Options::default(), KEEP_SECS);
        stale.store(Region::Asia, &other_plan, &[RawPlayer { account_id: Some("99".into()), ..player("Other") }], Options::default(), true);

        // Concurrent writer (like one_battle::keep) upgrades entries on disk while keeping `at` unchanged.
        let deep = DeepStats { has_pvp: true, pvp_battles: 123, ..Default::default() };
        let clan = PlayerClan { clan_id: Some(42), tag: Some("TAG".into()), role: Some("commander".into()), joined_at: Some(1_700_000_000) };
        let upgraded = json!({
            key(Region::Asia, "Abc"): {
                "at": at, "karma": true, "yuyuko": true, "full": true,
                "hint": base_hint(true),
                "player": RawPlayer {
                    karma: Some(77),
                    recent: Some(recent(7)),
                    deep: Some(deep.clone()),
                    clan: Some(clan.clone()),
                    ..player("Abc")
                }
            },
            key(Region::Asia, "NoHint"): {
                "at": at, "karma": false, "yuyuko": false, "full": true,
                "hint": base_hint(true),
                "player": RawPlayer {
                    account_id: Some("2".into()),
                    deep: Some(deep.clone()),
                    clan: Some(clan.clone()),
                    ..player("NoHint")
                }
            },
            key(Region::Asia, "KeepMine"): {
                "at": at, "karma": true, "yuyuko": true, "full": false,
                "player": RawPlayer { account_id: Some("3".into()), recent: Some(recent(2)), ..player("KeepMine") }
            },
            key(Region::Asia, "Split"): {
                "at": at, "karma": false, "yuyuko": false, "full": true,
                "player": RawPlayer {
                    account_id: Some("4".into()),
                    deep: Some(deep.clone()),
                    clan: Some(clan.clone()),
                    ..player("Split")
                }
            },
            key(Region::Asia, "DiffAcc"): {
                "at": at, "karma": true, "yuyuko": true, "full": true,
                "player": RawPlayer {
                    account_id: Some("555".into()),
                    karma: Some(88),
                    deep: Some(deep),
                    clan: Some(clan),
                    ..player("DiffAcc")
                }
            },
        });
        std::fs::write(&path, serde_json::to_vec(&upgraded).unwrap()).unwrap();

        // Stale writer flushes with merge_save().
        stale.merge_save().unwrap();

        let reloaded = PlayerCache::load(Some(path));
        let abc = &reloaded.entries[&key(Region::Asia, "Abc")];
        assert_eq!(abc.at, at);
        assert!(abc.karma && abc.yuyuko && abc.full);
        assert_eq!(abc.player.karma, Some(77));
        assert_eq!(abc.player.recent.as_ref().unwrap().battles, 7);
        assert_eq!(abc.player.deep.as_ref().unwrap().pvp_battles, 123);
        assert_eq!(abc.player.clan.as_ref().unwrap().clan_id, Some(42));
        let research = reloaded.get(Region::Asia, "Abc", Options { karma: true, yuyuko: true, mode: Mode::Full }, KEEP_SECS, at + 5).unwrap().research("99", &catalog);
        assert_eq!(research["origin_source"], "wg");
        assert_eq!(research["deep_origin"]["kind"], "refresh");
        assert_eq!(research["deep_origin"]["fetched_at"], 1_700_001_050);

        let no_hint = reloaded.get(Region::Asia, "NoHint", Options { karma: false, yuyuko: false, mode: Mode::Full }, KEEP_SECS, at + 5).unwrap().research("99", &catalog);
        assert_eq!(no_hint["deep_origin"]["kind"], "refresh");
        assert!(no_hint["origin_source"].is_null(), "only deep provenance should be adopted when self had no hint");

        let keep_mine = &reloaded.entries[&key(Region::Asia, "KeepMine")];
        assert_eq!(keep_mine.player.recent.as_ref().unwrap().battles, 9, "in-memory refresh must not be rolled back by older disk value at same timestamp");

        let split = &reloaded.entries[&key(Region::Asia, "Split")];
        assert!(split.karma && split.full);
        assert_eq!(split.player.karma, Some(11));
        assert_eq!(split.player.deep.as_ref().unwrap().pvp_battles, 123);
        assert_eq!(split.player.clan.as_ref().unwrap().clan_id, Some(42));

        let diff_acc = &reloaded.entries[&key(Region::Asia, "DiffAcc")];
        assert_eq!(diff_acc.player.account_id.as_deref(), Some("5"));
        assert!(!diff_acc.karma && !diff_acc.full && diff_acc.player.karma.is_none() && diff_acc.player.clan.is_none());

        assert!(reloaded.entries.contains_key(&key(Region::Asia, "Other")));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn merge_save_isolates_same_timestamp_hint_provenance_and_base_xp() {
        use serde_json::json;
        let dir = std::env::temp_dir().join(format!("potato-cache-merge-prov-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("players.json");
        let catalog = crate::ships::Catalog::load(None);
        let at = now();

        let relay_hint = json!({
            "source": "relay",
            "at": 1_700_001_000,
            "times": [null, null],
            "ship_times": [null, null]
        });
        let wg_hint = json!({
            "source": "wg",
            "at": 1_700_001_000,
            "times": [1_700_000_000, 1_700_000_010],
            "ship_times": [null, null],
            "pvp": [0, 0],
            "solo": [0, 0]
        });
        let vortex_hint = |deep_kind: &str| {
            json!({
                "source": "vortex",
                "at": 1_700_001_000,
                "times": [1_700_000_000, 1_700_000_010],
                "ship_at": 1_700_001_005,
                "ship_id": 99,
                "ship_times": [1_700_000_000, 1_700_000_010],
                "pvp": [12, 0],
                "solo": [4, 0],
                "complete": true,
                "deep": {
                    "kind": deep_kind,
                    "source": "vortex",
                    "times": [1_700_000_000, 1_700_000_010],
                    "fetched_at": 1_700_001_060,
                    "default_mask": 0,
                    "capped_mask": 0
                },
                "retained_xp": {
                    "source": "vortex",
                    "fetched_at": 1_700_000_500,
                    "times": [1_700_000_000, 1_700_000_010]
                }
            })
        };

        let fought = |battles| Combat { battles, ..Default::default() };
        let initial = json!({
            // Relay hit that already has `deep` (`took_deep == false`): must not adopt Vortex masks/deep/retained_xp/base_xp.
            key(Region::Asia, "RelayHasDeep"): {
                "at": at, "karma": false, "yuyuko": false, "full": false,
                "hint": relay_hint,
                "player": RawPlayer {
                    account_id: Some("10".into()),
                    overall: fought(50),
                    ships: HashMap::from([("99".into(), fought(50))]),
                    deep: Some(DeepStats { has_pvp: true, pvp_battles: 50, ..Default::default() }),
                    base_xp: None,
                    ..player("RelayHasDeep")
                }
            },
            // Relay hit without `deep` (`took_deep == true`): adopts ONLY `deep` + `deep_origin`, never Vortex stats masks/times/retained_xp/base_xp.
            key(Region::Asia, "RelayNoDeep"): {
                "at": at, "karma": false, "yuyuko": false, "full": false,
                "hint": relay_hint,
                "player": RawPlayer {
                    account_id: Some("11".into()),
                    overall: fought(100),
                    ships: HashMap::from([("99".into(), fought(100))]),
                    deep: None,
                    base_xp: None,
                    ..player("RelayNoDeep")
                }
            },
            // WG fallback (100 battles, base_xp: None) vs Vortex (101 battles, base_xp: Some(500_000)): must never cross-merge base_xp.
            key(Region::Asia, "WgFallback"): {
                "at": at, "karma": false, "yuyuko": false, "full": false,
                "hint": wg_hint,
                "player": RawPlayer {
                    account_id: Some("12".into()),
                    overall: fought(100),
                    base_xp: None,
                    ..player("WgFallback")
                }
            }
        });
        std::fs::write(&path, serde_json::to_vec(&initial).unwrap()).unwrap();

        let mut mine = PlayerCache::load(Some(path.clone()));
        let other_plan = mine.plan(Region::Asia, &["TriggerWrite".into()], Options::default(), KEEP_SECS);
        mine.store(Region::Asia, &other_plan, &[RawPlayer { account_id: Some("99".into()), ..player("TriggerWrite") }], Options::default(), true);

        let disk = json!({
            key(Region::Asia, "RelayHasDeep"): {
                "at": at, "karma": true, "yuyuko": false, "full": true,
                "hint": vortex_hint("account"),
                "player": RawPlayer {
                    account_id: Some("10".into()),
                    overall: fought(51),
                    ships: HashMap::from([("99".into(), fought(51))]),
                    karma: Some(9),
                    deep: Some(DeepStats { has_pvp: true, pvp_battles: 51, ..Default::default() }),
                    clan: Some(PlayerClan { clan_id: Some(7), tag: Some("C".into()), role: None, joined_at: None }),
                    base_xp: Some(99_999),
                    ..player("RelayHasDeep")
                }
            },
            key(Region::Asia, "RelayNoDeep"): {
                "at": at, "karma": true, "yuyuko": false, "full": true,
                "hint": vortex_hint("refresh"),
                "player": RawPlayer {
                    account_id: Some("11".into()),
                    overall: fought(101),
                    ships: HashMap::from([("99".into(), fought(101))]),
                    karma: Some(15),
                    deep: Some(DeepStats { has_pvp: true, pvp_battles: 100, ..Default::default() }),
                    clan: Some(PlayerClan { clan_id: Some(8), tag: Some("D".into()), role: None, joined_at: None }),
                    base_xp: Some(123_456),
                    ..player("RelayNoDeep")
                }
            },
            key(Region::Asia, "WgFallback"): {
                "at": at, "karma": true, "yuyuko": false, "full": false,
                "hint": vortex_hint("account"),
                "player": RawPlayer {
                    account_id: Some("12".into()),
                    overall: fought(101),
                    karma: Some(20),
                    base_xp: Some(500_000),
                    ..player("WgFallback")
                }
            }
        });
        std::fs::write(&path, serde_json::to_vec(&disk).unwrap()).unwrap();

        mine.merge_save().unwrap();
        let reloaded = PlayerCache::load(Some(path));

        // 1) RelayHasDeep: took_deep == false => stats-level hint, deep, deep_origin, base_xp, retained_xp stay isolated.
        let r1 = reloaded.get(Region::Asia, "RelayHasDeep", Options { karma: true, yuyuko: false, mode: Mode::Full }, KEEP_SECS, at + 5).unwrap();
        assert_eq!(r1.deep.as_ref().unwrap().pvp_battles, 50);
        assert_eq!(r1.karma, Some(9));
        assert_eq!(r1.clan.as_ref().unwrap().clan_id, Some(7));
        assert!(r1.base_xp.is_none());
        let res1 = r1.research("99", &catalog);
        assert_eq!(res1["origin_source"], "relay");
        assert!(res1["pvp"]["missing_mask"].is_null());
        assert!(res1["account_updated_at"].is_null() && res1["last_battle_time"].is_null());
        assert!(res1["ship_fetched_at"].is_null());
        assert_eq!(res1["ship_coverage"], "unverified");
        assert!(res1["deep_origin"].is_null(), "must not graft Vortex deep_origin onto Relay's existing deep");
        assert!(res1["base_xp_applied"].is_null() && res1["base_xp_retained"].is_null());

        // 2) RelayNoDeep: took_deep == true => adopts deep + deep_origin only; stats-level hint & base_xp stay isolated.
        let r2 = reloaded.get(Region::Asia, "RelayNoDeep", Options { karma: true, yuyuko: false, mode: Mode::Full }, KEEP_SECS, at + 5).unwrap();
        assert_eq!(r2.deep.as_ref().unwrap().pvp_battles, 100);
        assert!(r2.base_xp.is_none());
        let res2 = r2.research("99", &catalog);
        assert_eq!(res2["origin_source"], "relay");
        assert!(res2["pvp"]["missing_mask"].is_null());
        assert!(res2["account_updated_at"].is_null() && res2["last_battle_time"].is_null());
        assert!(res2["ship_fetched_at"].is_null());
        assert_eq!(res2["ship_coverage"], "unverified");
        assert_eq!(res2["deep_origin"]["kind"], "refresh");
        assert_eq!(res2["deep_origin"]["source"], "vortex");
        assert_eq!(res2["deep_origin"]["fetched_at"], 1_700_001_060);
        assert!(res2["base_xp_applied"].is_null() && res2["base_xp_retained"].is_null());

        // 3) WgFallback: must not inherit Vortex's 101-battle base_xp onto WG's 100-battle stats.
        let r3 = reloaded.get(Region::Asia, "WgFallback", Options { karma: true, yuyuko: false, mode: Mode::NoApi }, KEEP_SECS, at + 5).unwrap();
        assert_eq!(r3.overall.battles, 100);
        assert!(r3.base_xp.is_none());
        assert_eq!(r3.karma, Some(20));
        let res3 = r3.research("99", &catalog);
        assert_eq!(res3["origin_source"], "wg");
        assert!(res3["base_xp_applied"].is_null() && res3["base_xp_retained"].is_null());

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn non_cw_wg_cross_server_cache_keys_by_real_realm() {
        let mut cache = PlayerCache::load(None);
        let arena = crate::arena::parse_arena_bytes(
            br#"{"matchGroup":"cooperative","vehicles":[{"name":"_Saki","shipId":1,"relation":0,"id":10},{"name":"EuMate","shipId":2,"relation":1,"id":11}]}"#,
        )
        .unwrap();
        let ids = HashMap::from([
            ("_Saki".to_string(), crate::live::replay::RosterAccount { human: Some(2_007_854_337), has_bot: false }),
            ("EuMate".to_string(), crate::live::replay::RosterAccount { human: Some(749_059_438), has_bot: false }),
        ]);
        let opts = Options::default();
        let plan = cache.roster_plan(Region::Asia, &arena, opts, &ids);
        assert_eq!(plan.need_stats, vec![true, true]);

        let mut fetched = plan.players.clone();
        fetched[0].status = Status::Ready;
        fetched[0].overall.battles = 100;
        fetched[1].status = Status::Ready;
        fetched[1].overall.battles = 200;
        cache.store(Region::Asia, &plan, &fetched, opts, true);

        // Stored under each player's real WG realm, not Asia for the EU player.
        assert!(cache.get(Region::Eu, "EuMate", opts, KEEP_SECS, now()).is_some());
        assert!(cache.get(Region::Asia, "EuMate", opts, KEEP_SECS, now()).is_none());

        // Subsequent Asia battle with same EU id hits Eu cache; same-named Asia account does not collide.
        let hit = cache.roster_plan(Region::Asia, &arena, opts, &ids);
        assert_eq!(hit.need_stats, vec![false, false]);
        assert_eq!(hit.players[1].overall.battles, 200);

        let same_name_asia = HashMap::from([
            ("_Saki".to_string(), crate::live::replay::RosterAccount { human: Some(2_007_854_337), has_bot: false }),
            ("EuMate".to_string(), crate::live::replay::RosterAccount { human: Some(2_000_000_099), has_bot: false }),
        ]);
        let miss = cache.roster_plan(Region::Asia, &arena, opts, &same_name_asia);
        assert_eq!(miss.need_stats, vec![false, true]);
    }
}
