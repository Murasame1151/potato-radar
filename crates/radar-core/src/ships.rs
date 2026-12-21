//! Ship catalog: ApeRadar's bundled ships.json plus encyclopedia lookups for new ids.
//! Names stay in English.
pub mod archive;
use crate::api::Http;
use crate::game::Region;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogShip {
    #[serde(rename = "name_en-us")]
    pub name: String,
    pub nation: String,
    pub tier: u8,
    #[serde(rename = "type")]
    pub kind: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Ship {
    pub id: String,
    pub name: String,
    pub tier: u8,
    /// AirCarrier | Battleship | Cruiser | Destroyer | Submarine | Unknown
    pub kind: String,
    pub nation: String,
    /// A ship no table has (a test ship) sails as this one: its tier, class and nation are this one's, and the models
    /// read this id (`battle::stand_ins`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stand_in: Option<String>,
    /// True when resolved from the Lesta (Mir Korabley) catalog.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub lesta: bool,
}

#[derive(Deserialize)]
struct CatalogFile {
    ships: HashMap<String, CatalogShip>,
}

#[derive(Clone)]
pub struct Catalog {
    ships: Arc<HashMap<String, CatalogShip>>,
    cache_file: Option<PathBuf>,
    /// Lesta's table lies on top (`load_for`): no encyclopedia lookups, nothing saved.
    lesta: bool,
    /// The ships this catalogue took from WG's encyclopedia: what `save` adds to `ships-extra.json`.
    learned: HashSet<String>,
    /// How strong each ship is among its tier and class (`shiptool`), by the ships known when the catalogue was read:
    /// a ship learned later has none until the next battle.
    strength: Arc<crate::shiptool::Strength>,
    strength_table: Arc<crate::shiptool::Table>,
    /// The ships still in testing (`testing_of`): the last whole encyclopedia's, else the bundled list.
    testing: Arc<HashSet<String>>,
}

/// experimental ships and Schlieffen (co-op only), by the game's own groups on 2026-12-17.
const NOT_IN_TESTING: [&str; 7] = ["3531519984", "3540989648", "3550394096", "3550427120", "3551442384", "3552491344", "3330225968"];

/// serve's fill_all and a battle's fill_missing may save at once: one read-and-write at a time for both
/// `ships-extra.json` and `ships-testing.json`.
static SAVING: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn bundled_testing() -> Arc<HashSet<String>> {
    static BUNDLED: OnceLock<Arc<HashSet<String>>> = OnceLock::new();
    Arc::clone(BUNDLED.get_or_init(|| Arc::new(serde_json::from_str(include_str!("../resources/ships-testing.json")).expect("bundled ships-testing.json"))))
}

/// Single-ship testing check (`fill_missing`): `has_demo_profile`, or `demoWithoutStatsPrem` (neither premium nor
fn looks_testing(id: &str, s: &serde_json::Value) -> bool {
    if !s.is_object() || NOT_IN_TESTING.contains(&id) {
        return false;
    }
    let flag = |k: &str| s[k].as_bool().unwrap_or(false);
    let has_next = s["next_ships"].as_object().is_some_and(|n| !n.is_empty());
    flag("has_demo_profile") || !(flag("is_premium") || flag("is_special") || has_next)
}

fn parse_ship(s: &serde_json::Value) -> Option<CatalogShip> {
    let (Some(name), Some(tier)) = (s["name"].as_str(), s["tier"].as_u64()) else { return None };
    Some(CatalogShip {
        name: name.into(),
        nation: s["nation"].as_str().unwrap_or("unknown").into(),
        tier: tier as u8,
        kind: s["type"].as_str().unwrap_or("Unknown").into(),
    })
}

/// The encyclopedia's ships still in testing (ST, CC, NDA): the game's groups `demoWithoutStats`, flagged
/// `has_demo_profile`, and `demoWithoutStatsPrem`, which has no flag and shows as a ship neither premium nor special in
/// nothing else. `ships` is the whole encyclopedia, `ship_id: {is_premium, is_special, has_demo_profile, next_ships}`.
pub fn testing_of(ships: &serde_json::Map<String, serde_json::Value>) -> HashSet<String> {
    let flag = |s: &serde_json::Value, k: &str| s[k].as_bool().unwrap_or(false);
    let mut in_tree = HashSet::new();
    for (id, s) in ships {
        if let Some(next) = s["next_ships"].as_object().filter(|n| !n.is_empty()) {
            in_tree.extend(next.keys().cloned().chain([id.clone()]));
        }
    }
    let testing = |id: &String, s: &serde_json::Value| {
        flag(s, "has_demo_profile") || !(flag(s, "is_premium") || flag(s, "is_special") || in_tree.contains(id))
    };
    ships.iter().filter(|(id, s)| s.is_object() && !NOT_IN_TESTING.contains(&id.as_str()) && testing(id, s)).map(|(id, _)| id.clone()).collect()
}

/// An encyclopedia/ships request; Lesta's and the China server have none of their own here: the European and the
/// Asian one answer for them (ships only they have stay unknown).
fn encyclopedia(http: &Http, region: Region, params: &[(&str, &str)]) -> Result<String> {
    let region = match region {
        Region::Ru => Region::Eu,
        Region::Cn => Region::Asia,
        other => other,
    };
    let params: Vec<(&str, &str)> = [("fields", "ship_id,name,nation,tier,type,is_premium,is_special,has_demo_profile,next_ships"), ("language", "en")].into_iter().chain(params.iter().copied()).collect();
    http.wg_url(region, "encyclopedia/ships", &params)
}

/// `ships-testing.json` beside the catalogue file: the list the last whole encyclopedia gave.
fn testing_file(cache_file: Option<&PathBuf>) -> Option<PathBuf> {
    cache_file.map(|p| p.with_file_name("ships-testing.json"))
}

fn bundled_wg() -> &'static HashMap<String, CatalogShip> {
    static BUNDLED: OnceLock<HashMap<String, CatalogShip>> = OnceLock::new();
    BUNDLED.get_or_init(|| serde_json::from_str::<CatalogFile>(include_str!("../resources/ships.json")).expect("bundled ships.json").ships)
}

fn bundled_lesta() -> &'static HashMap<String, CatalogShip> {
    static BUNDLED: OnceLock<HashMap<String, CatalogShip>> = OnceLock::new();
    BUNDLED.get_or_init(|| serde_json::from_str::<CatalogFile>(include_str!("../resources/ships-lesta.json")).expect("bundled ships-lesta.json").ships)
}

type FileStamp = Option<(u64, Option<SystemTime>)>;
type BaseKey = (Option<PathBuf>, bool, bool);
struct CachedBase {
    stamps: (FileStamp, FileStamp, FileStamp),
    ships: Arc<HashMap<String, CatalogShip>>,
    strength: Arc<crate::shiptool::Strength>,
    strength_table: Arc<crate::shiptool::Table>,
    testing: Arc<HashSet<String>>,
}

static BASE_CACHE: OnceLock<Mutex<HashMap<BaseKey, CachedBase>>> = OnceLock::new();

fn file_stamp(path: Option<&PathBuf>) -> FileStamp {
    let m = std::fs::metadata(path?).ok()?;
    Some((m.len(), m.modified().ok()))
}

fn invalidate_base_cache(cache_file: &PathBuf) {
    if let Some(cache) = BASE_CACHE.get() {
        cache.lock().unwrap_or_else(|e| e.into_inner()).retain(|(p, _, _), _| p.as_ref() != Some(cache_file));
    }
}

impl Catalog {
    /// Snapshot of the effective table, including locally filled ships. Never include the cache path.
    pub fn table_versions(&self, expected: &crate::expected::ExpectedMap) -> (String, Option<String>) {
        use sha2::{Digest, Sha256};
        let mut ships: Vec<_> = self.ships.iter().collect();
        ships.sort_unstable_by_key(|(k, _)| *k);
        let mut table = Sha256::new();
        for (id, ship) in ships {
            table.update(id.as_bytes());
            table.update([0, ship.tier]);
            table.update(ship.kind.as_bytes());
            table.update([0]);
        }
        let mut rows: Vec<_> = expected.iter().collect();
        rows.sort_unstable_by_key(|(k, _)| *k);
        let mut values = Sha256::new();
        for (id, row) in rows {
            values.update(id.as_bytes());
            values.update([0]);
            for n in [row.damage, row.frags, row.win_rate] {
                values.update(n.to_le_bytes());
            }
        }
        (crate::seal::hex(&table.finalize()), (!expected.is_empty()).then(|| crate::seal::hex(&values.finalize())))
    }

    /// `cache_file` keeps ships fetched from the encyclopedia between runs. Both realms' ships, WG's where an id is
    /// both's: for what has no battle to tell the realm by (the models' kept seats, tests).
    pub fn load(cache_file: Option<PathBuf>) -> Self {
        Self::load_cached(cache_file, true, false)
    }

    /// The table of one realm: WG's (with what the encyclopedia added, `ships-extra.json`), and for a battle of Lesta's
    /// client (`Arena::lesta`) Lesta's on top of it, where the same id can be another ship (3340711376: WG's Rodina
    /// Golden, tier 10; Lesta's Nesokrushimy, tier 11).
    pub fn load_for(cache_file: Option<PathBuf>, lesta: bool) -> Self {
        Self::load_cached(cache_file, false, lesta)
    }

    fn load_cached(cache_file: Option<PathBuf>, both_realms: bool, lesta: bool) -> Self {
        let test_path = testing_file(cache_file.as_ref());
        let st_path = cache_file.as_deref().and_then(|p| p.parent()).map(crate::shiptool::file);
        let stamps = (file_stamp(cache_file.as_ref()), file_stamp(test_path.as_ref()), file_stamp(st_path.as_ref()));
        let key = (cache_file.clone(), both_realms, lesta);
        let cache = BASE_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        if let Some(hit) = cache.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
            if hit.stamps == stamps {
                return Self {
                    ships: Arc::clone(&hit.ships),
                    cache_file,
                    lesta,
                    learned: HashSet::new(),
                    strength: Arc::clone(&hit.strength),
                    strength_table: Arc::clone(&hit.strength_table),
                    testing: Arc::clone(&hit.testing),
                };
            }
        }
        let mut ships = if both_realms {
            let mut m = bundled_lesta().clone();
            m.extend(bundled_wg().iter().map(|(k, v)| (k.clone(), v.clone())));
            m
        } else {
            bundled_wg().clone()
        };
        if let Some(extra) = cache_file.as_ref().and_then(|p| std::fs::read_to_string(p).ok()) {
            if let Ok(extra) = serde_json::from_str::<HashMap<String, CatalogShip>>(&extra) {
                ships.extend(extra);
            }
        }
        // over what the encyclopedia (WG's) gave: an id of both realms is Lesta's ship in Lesta's battles
        if lesta {
            ships.extend(bundled_lesta().iter().map(|(k, v)| (k.clone(), v.clone())));
        }
        // ShipTool's table lies beside the catalogue file (`shiptool::refresh` puts it there); without one, the built-in
        let table = Arc::new(crate::shiptool::load(st_path.as_deref()));
        let strength = Arc::new(crate::shiptool::strength(&table, |id| ships.get(id).map(|s| (s.tier, s.kind.clone()))));
        let testing = test_path
            .as_ref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| serde_json::from_str(&s).ok())
            .map(Arc::new)
            .unwrap_or_else(bundled_testing);
        let ships = Arc::new(ships);
        cache.lock().unwrap_or_else(|e| e.into_inner()).insert(
            key,
            CachedBase { stamps, ships: Arc::clone(&ships), strength: Arc::clone(&strength), strength_table: Arc::clone(&table), testing: Arc::clone(&testing) },
        );
        Self { ships, cache_file, lesta, learned: HashSet::new(), strength, strength_table: table, testing }
    }

    /// A ship no table has (a test ship from a test client, or one the encyclopedia has not got yet) or one in testing.
    pub fn is_test(&self, id: &str) -> bool {
        !self.ships.contains_key(id) || self.testing.contains(id)
    }

    /// The player sails a test ship (`is_test`) in this battle (an arena block as JSON: a replay's header): its replay is
    /// left alone and it is not sent. Only the player's own ship counts (user, 2026-12-17: "过滤只过滤本人玩这个船。nda
    /// 只限制这个，其他人看到不管"). Never on Lesta's server: its own ships and its testing are not in these tables
    /// (user, 2026-12-17: "查不到的船不管"；"莱服先不过滤").
    pub fn plays_test_ship(&self, arena: &serde_json::Value) -> bool {
        !crate::live::lesta::is(arena)
            && arena["vehicles"].as_array().into_iter().flatten().filter(|v| v["relation"] == 0).filter_map(|v| v["shipId"].as_u64()).any(|id| self.is_test(&id.to_string()))
    }

    /// Points of win rate the ship stands above its tier and class at low, medium, high skill and for everybody.
    pub fn strength(&self, id: &str) -> Option<[Option<f64>; 4]> {
        self.strength.get(id).copied()
    }

    pub fn get(&self, id: &str) -> Ship {
        match self.ships.get(id) {
            Some(s) => Ship { id: id.into(), name: s.name.clone(), tier: s.tier, kind: s.kind.clone(), nation: s.nation.clone(), stand_in: None, lesta: self.lesta },
            None => Ship { id: id.into(), name: "Unknown ship".into(), tier: 0, kind: "Unknown".into(), nation: "unknown".into(), stand_in: None, lesta: self.lesta },
        }
    }

    pub fn tier(&self, id: &str) -> Option<u8> {
        self.ships.get(id).map(|s| s.tier)
    }

    pub(crate) fn group_key(&self, id: &str) -> Option<(&str, u8, &str)> {
        self.ships.get(id).map(|s| (s.kind.as_str(), s.tier, s.nation.as_str()))
    }

    /// The ids among `ids` that are in no table yet.
    pub fn missing<'a>(&self, ids: &'a [String]) -> Vec<&'a String> {
        let mut missing: Vec<&String> = ids.iter().filter(|id| !self.ships.contains_key(*id)).collect();
        missing.sort();
        missing.dedup();
        missing
    }

    /// One encyclopedia entry; false when it is no ship (an id WG does not know answers with null) or known already.
    fn take(&mut self, id: &str, s: &serde_json::Value) -> bool {
        if self.ships.contains_key(id) {
            return false;
        }
        let Some(ship) = parse_ship(s) else { return false };
        Arc::make_mut(&mut self.ships).insert(id.into(), ship);
        self.learned.insert(id.into());
        true
    }

    /// Fetches unknown ids from the encyclopedia (ApeRadar `getShips`), then persists them. Not for Lesta's table:
    /// WG's encyclopedia would answer an id Lesta's new ship shares with another ship of WG's.
    pub async fn fill_missing(&mut self, http: &Http, region: Region, ids: &[String]) -> Result<()> {
        if self.lesta {
            return Ok(());
        }
        let (mut fetched, mut flagged) = (Vec::new(), Vec::new());
        for batch in self.missing(ids).chunks(100) {
            let joined = batch.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(",");
            let url = encyclopedia(http, region, &[("ship_id", &joined), ("limit", "100")])?;
            let data = http.wg_json(&url).await?["data"].clone();
            for id in batch {
                let ship = &data[id.as_str()];
                if let Some(parsed) = parse_ship(ship) {
                    if looks_testing(id, ship) {
                        flagged.push(id.to_string());
                    }
                    fetched.push((id.to_string(), parsed));
                }
            }
        }
        // Persist testing flags before taking ships into `self.ships` / `ships-extra.json`, so a failure never leaves an
        // NDA test ship known without its testing flag.
        if !flagged.is_empty() {
            self.merge_testing(&flagged)?;
            Arc::make_mut(&mut self.testing).extend(flagged);
        }
        if !fetched.is_empty() {
            self.learned.extend(fetched.iter().map(|(id, _)| id.clone()));
            Arc::make_mut(&mut self.ships).extend(fetched);
            self.save()?;
        }
        Ok(())
    }

    /// Adds newly flagged test ships to `ships-testing.json` on disk under `SAVING` without clobbering concurrent `fill_all` updates.
    fn merge_testing(&self, flagged: &[String]) -> Result<()> {
        if let Some(path) = testing_file(self.cache_file.as_ref()) {
            let _held = SAVING.lock().unwrap_or_else(|e| e.into_inner());
            let mut on_disk: HashSet<String> = std::fs::read_to_string(&path).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_else(|| (*bundled_testing()).clone());
            on_disk.extend(flagged.iter().cloned());
            let mut ids: Vec<&String> = on_disk.iter().collect();
            ids.sort();
            crate::cache::replace(&path, serde_json::to_vec(&ids)?)?;
            if let Some(cf) = &self.cache_file {
                invalidate_base_cache(cf);
            }
        }
        Ok(())
    }

    /// Replaces `ships-testing.json` wholesale from the full encyclopedia under `SAVING`.
    fn replace_testing(&self, testing: &HashSet<String>) -> Result<()> {
        if let Some(path) = testing_file(self.cache_file.as_ref()) {
            let _held = SAVING.lock().unwrap_or_else(|e| e.into_inner());
            let mut ids: Vec<&String> = testing.iter().collect();
            ids.sort();
            crate::cache::replace(&path, serde_json::to_vec(&ids)?)?;
            if let Some(cf) = &self.cache_file {
                invalidate_base_cache(cf);
            }
        }
        Ok(())
    }

    /// Every ship of the encyclopedia that is in no table yet, page by page; returns how many were new. The file is
    /// written even when nothing was: its age says when this last succeeded. The ships in testing are worked out
    /// afresh from the whole of it (`testing_of`), so a ship out of testing leaves the list.
    pub async fn fill_all(&mut self, http: &Http, region: Region) -> Result<usize> {
        anyhow::ensure!(!self.lesta, "莱服船表不和 WG 百科对");
        let (mut added, mut page, mut pages, mut all) = (0, 1, 1, serde_json::Map::new());
        while page <= pages {
            let url = encyclopedia(http, region, &[("limit", "100"), ("page_no", &page.to_string())])?;
            let answer = http.wg_json(&url).await?;
            pages = answer["meta"]["page_total"].as_u64().unwrap_or(1);
            for (id, ship) in answer["data"].as_object().into_iter().flatten() {
                all.insert(id.clone(), ship.clone());
            }
            page += 1;
        }
        let testing = testing_of(&all);
        // a season has some tens; hundreds mean the answer lost its flags, and would keep the player's own battles out
        anyhow::ensure!(testing.len() <= 200, "测试船名单算出 {} 条，不像真的，没换", testing.len());
        self.replace_testing(&testing)?;
        self.testing = Arc::new(testing);
        for (id, ship) in &all {
            added += self.take(id, ship) as usize;
        }
        self.save()?;
        Ok(added)
    }

    /// The ships learned from the encyclopedia, to the file: these and the ones already there, which another task may
    /// have added since this catalogue was read. Only what WG's encyclopedia gave, never a bundled table's ship (a
    /// Lesta one would read as WG's in WG's battles).
    fn save(&self) -> Result<()> {
        let Some(path) = &self.cache_file else { return Ok(()) };
        let _held = SAVING.lock().unwrap_or_else(|e| e.into_inner());
        let mut extra: HashMap<String, CatalogShip> = std::fs::read_to_string(path).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
        extra.extend(self.learned.iter().filter_map(|id| self.ships.get(id).map(|ship| (id.clone(), ship.clone()))));
        let res = crate::cache::replace(path, serde_json::to_vec_pretty(&extra)?);
        if res.is_ok() {
            invalidate_base_cache(path);
        }
        Ok(res?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn bundled_catalog() {
        let c = super::Catalog::load(None);
        assert_eq!(c.get("3248404240").name, "Statenland");
        assert_eq!(c.get("1").tier, 0);
        assert_eq!(c.get("3340711632").tier, 10); // Tōgasa Golden, added from the encyclopedia on 2026-12-12
    }

    /// The whole encyclopedia in two pages: new ships are added, a ship the tables have keeps its entry, the file holds
    /// only what the bundled table lacks, and a second catalogue read before this one wrote does not lose its ships.
    #[test]
    fn the_whole_encyclopedia_is_merged_in() {
        let dir = std::env::temp_dir().join(format!("potato-radar-ships-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("ships-extra.json");
        let mut http = Http::new(Default::default()).unwrap();
        http.answer = Some(std::sync::Arc::new(|url: &str| {
            let ship = |name: &str, tier: u8| serde_json::json!({"name": name, "nation": "usa", "tier": tier, "type": "Cruiser"});
            let data = if url.contains("ship_id=7") {
                serde_json::json!({"7": ship("Seven", 7)})
            } else if url.contains("page_no=1") {
                serde_json::json!({"1": ship("One", 9), "3248404240": ship("Renamed", 1), "2": null})
            } else {
                serde_json::json!({"3": ship("Three", 10)})
            };
            (Duration::ZERO, Some(serde_json::json!({"status": "ok", "meta": {"page_total": 2}, "data": data})))
        }));
        let run = async {
            let (mut all, mut other) = (Catalog::load(Some(file.clone())), Catalog::load(Some(file.clone())));
            assert_eq!(all.fill_all(&http, Region::Asia).await.unwrap(), 2);
            assert_eq!((all.get("1").tier, all.get("3").name.as_str(), all.get("3248404240").name.as_str(), all.get("2").tier), (9, "Three", "Statenland", 0));
            other.fill_missing(&http, Region::Asia, &["7".to_string()]).await.unwrap();
        };
        tokio::runtime::Builder::new_current_thread().enable_all().start_paused(true).build().unwrap().block_on(run);
        let saved: HashMap<String, CatalogShip> = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        let mut ids: Vec<&str> = saved.keys().map(String::as_str).collect();
        ids.sort();
        assert_eq!(ids, ["1", "3", "7"]);
        assert!(Catalog::load(Some(file.clone())).is_test("1"));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// ship are not.
    #[test]
    fn ships_in_testing() {
        let all = serde_json::json!({
            "10": {"has_demo_profile": true, "is_special": true, "is_premium": false, "next_ships": {}},
            "11": {"has_demo_profile": false, "is_special": false, "is_premium": false, "next_ships": {}},
            "20": {"has_demo_profile": false, "is_special": false, "is_premium": false, "next_ships": {"21": 1000}},
            "21": {"has_demo_profile": false, "is_special": false, "is_premium": false, "next_ships": {}},
            "30": {"has_demo_profile": false, "is_special": false, "is_premium": true, "next_ships": {}},
            "31": {"has_demo_profile": false, "is_special": true, "is_premium": false, "next_ships": {}},
            (NOT_IN_TESTING[0]): {"has_demo_profile": false, "is_special": false, "is_premium": false, "next_ships": {}},
            "40": null,
        });
        let mut got: Vec<String> = testing_of(all.as_object().unwrap()).into_iter().collect();
        got.sort();
        assert_eq!(got, ["10", "11"]);
    }

    /// Only the player's own ship keeps a battle out: one in testing or in no table, not someone else's.
    #[test]
    fn only_the_players_own_test_ship_counts() {
        let c = Catalog::load(None);
        let (known, testing) = ("3760175088", "3248437232"); // Franklin D. Roosevelt; North Carolina 2, in testing on 2026-12-17
        assert!(!c.is_test(known) && c.is_test(testing) && c.is_test("1"));
        let battle = |mine: &str, theirs: &str| serde_json::json!({"vehicles": [{"relation": 0, "shipId": mine.parse::<u64>().unwrap()}, {"relation": 2, "shipId": theirs.parse::<u64>().unwrap()}]});
        assert!(!c.plays_test_ship(&battle(known, testing)));
        assert!(!c.plays_test_ship(&battle(known, "1")));
        assert!(c.plays_test_ship(&battle(testing, known)));
        assert!(c.plays_test_ship(&battle("1", known)));
        let mut lesta = battle(testing, known);
        lesta["clientVersionFromXml"] = serde_json::json!("26.12.0.0");
        assert!(!c.plays_test_ship(&lesta), "Lesta's battles are not filtered");
    }

    #[test]
    fn review_c04_1_fill_missing_respects_not_in_testing() {
        let dir = std::env::temp_dir().join(format!("potato-radar-ships-not-testing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("ships-extra.json");
        let mut http = Http::new(Default::default()).unwrap();
        http.answer = Some(std::sync::Arc::new(|_: &str| {
            let ship = serde_json::json!({"name": "Exp", "nation": "usa", "tier": 10, "type": "Cruiser", "is_premium": false, "is_special": false, "has_demo_profile": false, "next_ships": {}});
            (Duration::ZERO, Some(serde_json::json!({"status": "ok", "meta": {"page_total": 1}, "data": { (NOT_IN_TESTING[0]): ship }})))
        }));
        let mut catalog = Catalog::load(Some(file.clone()));
        Arc::make_mut(&mut catalog.ships).remove(NOT_IN_TESTING[0]);
        Arc::make_mut(&mut catalog.testing).remove(NOT_IN_TESTING[0]);
        tokio::runtime::Builder::new_current_thread().enable_all().start_paused(true).build().unwrap().block_on(catalog.fill_missing(&http, Region::Asia, &[NOT_IN_TESTING[0].to_string()])).unwrap();
        let got = [catalog.is_test(NOT_IN_TESTING[0]), Catalog::load(Some(file)).is_test(NOT_IN_TESTING[0])];
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(got, [false, false]);
    }

    #[test]
    fn lesta_and_wg_catalogs_are_isolated_by_realm() {
        let (wg, ru) = (Catalog::load_for(None, false), Catalog::load_for(None, true));
        assert_eq!(wg.get("3257808336").tier, 0); // Veles is Lesta-only
        assert_eq!(ru.get("3257808336").name, "Veles");
        assert_eq!(ru.get("3248404240").name, "Statenland");
        // one id, two ships
        assert_eq!((wg.get(SHARED).name.as_str(), wg.get(SHARED).tier, wg.get(SHARED).lesta), ("Rodina Golden", 10, false));
        assert_eq!((ru.get(SHARED).name.as_str(), ru.get(SHARED).tier, ru.get(SHARED).lesta), ("Nesokrushimy", 11, true));
        assert_eq!(Catalog::load(None).get(SHARED).tier, 10, "both realms' table: WG's where the id is both's");
    }

    /// WG's Rodina Golden and Lesta's Nesokrushimy.
    const SHARED: &str = "3340711376";

    /// `ships-extra.json` is WG's encyclopedia: it lies under Lesta's table, and takes what the encyclopedia gave even
    /// where Lesta has another ship of that id; it never takes a bundled table's ship.
    #[test]
    fn the_encyclopedias_ships_stay_wgs() {
        let dir = std::env::temp_dir().join(format!("potato-radar-ships-realms-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("ships-extra.json");
        let rodina = serde_json::json!({"name_en-us": "Rodina Golden", "nation": "ussr", "tier": 10, "type": "Battleship"});
        std::fs::write(&file, serde_json::json!({ SHARED: rodina }).to_string()).unwrap();
        assert_eq!(Catalog::load_for(Some(file.clone()), true).get(SHARED).tier, 11, "Lesta's ship over the cached WG one");

        // WG's encyclopedia gets a ship under an id only Lesta's table has (Veles)
        let mut http = Http::new(Default::default()).unwrap();
        http.answer = Some(std::sync::Arc::new(|_: &str| {
            let ship = serde_json::json!({"name": "New WG", "nation": "usa", "tier": 8, "type": "Cruiser", "is_premium": true});
            (Duration::ZERO, Some(serde_json::json!({"status": "ok", "meta": {"page_total": 1}, "data": {"3257808336": ship}})))
        }));
        let (mut wg, ids) = (Catalog::load_for(Some(file.clone()), false), ["3257808336".to_string()]);
        tokio::runtime::Builder::new_current_thread().enable_all().start_paused(true).build().unwrap().block_on(wg.fill_missing(&http, Region::Eu, &ids)).unwrap();
        let saved: HashMap<String, CatalogShip> = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        let mut ids: Vec<&str> = saved.keys().map(String::as_str).collect();
        ids.sort();
        let got = (ids, Catalog::load_for(Some(file.clone()), false).get("3257808336").name, Catalog::load_for(Some(file.clone()), true).get("3257808336").name);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(got, (vec!["3257808336", SHARED], "New WG".to_string(), "Veles".to_string()));
    }

    /// Lesta's table asks WG's encyclopedia nothing: it would answer with WG's ship of an id Lesta's new ship shares.
    #[test]
    fn lestas_table_asks_the_encyclopedia_nothing() {
        let asked = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut http = Http::new(Default::default()).unwrap();
        let count = asked.clone();
        http.answer = Some(std::sync::Arc::new(move |_: &str| {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            (Duration::ZERO, Some(serde_json::json!({"status": "ok", "meta": {"page_total": 1}, "data": {}})))
        }));
        let mut ru = Catalog::load_for(None, true);
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().start_paused(true).build().unwrap();
        rt.block_on(ru.fill_missing(&http, Region::Ru, &["1".to_string()])).unwrap();
        assert!(rt.block_on(ru.fill_all(&http, Region::Ru)).is_err());
        assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 0);
    }
}
