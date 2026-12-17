//! Ship catalog: ApeRadar's bundled ships.json plus encyclopedia lookups for new ids.
//! Names stay in English.
use crate::api::Http;
use crate::game::Region;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogShip {
    #[serde(rename = "name_en-us")]
    pub name: String,
    pub nation: String,
    pub tier: u8,
    #[serde(rename = "type")]
    pub kind: String,
}

#[derive(Debug, Clone, Serialize)]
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
}

#[derive(Deserialize)]
struct CatalogFile {
    ships: HashMap<String, CatalogShip>,
}

#[derive(Clone)]
pub struct Catalog {
    ships: HashMap<String, CatalogShip>,
    cache_file: Option<PathBuf>,
    /// How strong each ship is among its tier and class (`shiptool`), by the ships known when the catalogue was read:
    /// a ship learned later has none until the next battle.
    strength: std::sync::Arc<crate::shiptool::Strength>,
    /// The ships still in testing (`testing_of`): the last whole encyclopedia's, else the bundled list.
    testing: HashSet<String>,
}

/// experimental ships and Schlieffen (co-op only), by the game's own groups on 2026-12-17.
const NOT_IN_TESTING: [&str; 7] = ["3531519984", "3540989648", "3550394096", "3550427120", "3551442384", "3552491344", "3330225968"];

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

fn bundled() -> HashMap<String, CatalogShip> {
    serde_json::from_str::<CatalogFile>(include_str!("../resources/ships.json")).expect("bundled ships.json").ships
}

impl Catalog {
    /// `cache_file` keeps ships fetched from the encyclopedia between runs.
    pub fn load(cache_file: Option<PathBuf>) -> Self {
        let mut ships = bundled();
        if let Some(extra) = cache_file.as_ref().and_then(|p| std::fs::read_to_string(p).ok()) {
            if let Ok(extra) = serde_json::from_str::<HashMap<String, CatalogShip>>(&extra) {
                ships.extend(extra);
            }
        }
        // ShipTool's table lies beside the catalogue file (`shiptool::refresh` puts it there); without one, the built-in
        let table = crate::shiptool::load(cache_file.as_deref().and_then(|p| p.parent()).map(crate::shiptool::file).as_deref());
        let strength = crate::shiptool::strength(&table, |id| ships.get(id).map(|s| (s.tier, s.kind.clone())));
        let testing = testing_file(cache_file.as_ref())
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_else(|| serde_json::from_str(include_str!("../resources/ships-testing.json")).expect("bundled ships-testing.json"));
        Self { ships, cache_file, strength: std::sync::Arc::new(strength), testing }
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
            Some(s) => Ship { id: id.into(), name: s.name.clone(), tier: s.tier, kind: s.kind.clone(), nation: s.nation.clone(), stand_in: None },
            None => Ship { id: id.into(), name: "Unknown ship".into(), tier: 0, kind: "Unknown".into(), nation: "unknown".into(), stand_in: None },
        }
    }

    pub fn tier(&self, id: &str) -> Option<u8> {
        self.ships.get(id).map(|s| s.tier)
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
        let (Some(name), Some(tier), false) = (s["name"].as_str(), s["tier"].as_u64(), self.ships.contains_key(id)) else { return false };
        let ship = CatalogShip { name: name.into(), nation: s["nation"].as_str().unwrap_or("unknown").into(), tier: tier as u8, kind: s["type"].as_str().unwrap_or("Unknown").into() };
        self.ships.insert(id.into(), ship);
        true
    }

    /// Fetches unknown ids from the encyclopedia (ApeRadar `getShips`), then persists them.
    pub async fn fill_missing(&mut self, http: &Http, region: Region, ids: &[String]) -> Result<()> {
        let mut added = 0;
        for batch in self.missing(ids).chunks(100) {
            let joined = batch.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(",");
            let url = encyclopedia(http, region, &[("ship_id", &joined), ("limit", "100")])?;
            let data = http.wg_json(&url).await?["data"].clone();
            added += batch.iter().filter(|id| self.take(id, &data[id.as_str()])).count();
        }
        if added > 0 {
            self.save()?;
        }
        Ok(())
    }

    /// Every ship of the encyclopedia that is in no table yet, page by page; returns how many were new. The file is
    /// written even when nothing was: its age says when this last succeeded. The ships in testing are worked out
    /// afresh from the whole of it (`testing_of`), so a ship out of testing leaves the list.
    pub async fn fill_all(&mut self, http: &Http, region: Region) -> Result<usize> {
        let (mut added, mut page, mut pages, mut all) = (0, 1, 1, serde_json::Map::new());
        while page <= pages {
            let url = encyclopedia(http, region, &[("limit", "100"), ("page_no", &page.to_string())])?;
            let answer = http.wg_json(&url).await?;
            pages = answer["meta"]["page_total"].as_u64().unwrap_or(1);
            for (id, ship) in answer["data"].as_object().into_iter().flatten() {
                added += self.take(id, ship) as usize;
                all.insert(id.clone(), ship.clone());
            }
            page += 1;
        }
        self.save()?;
        let testing = testing_of(&all);
        // a season has some tens; hundreds mean the answer lost its flags, and would keep the player's own battles out
        anyhow::ensure!(testing.len() <= 200, "测试船名单算出 {} 条，不像真的，没换", testing.len());
        if let Some(path) = testing_file(self.cache_file.as_ref()) {
            let mut ids: Vec<&String> = testing.iter().collect();
            ids.sort();
            crate::cache::replace(&path, serde_json::to_vec(&ids)?)?;
        }
        self.testing = testing;
        Ok(added)
    }

    /// The ships the bundled table lacks, to the file: these and the ones already there, which another task may have
    /// added since this catalogue was read.
    fn save(&self) -> Result<()> {
        let Some(path) = &self.cache_file else { return Ok(()) };
        let base = bundled();
        let mut extra: HashMap<String, CatalogShip> = std::fs::read_to_string(path).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
        extra.extend(self.ships.iter().filter(|(id, _)| !base.contains_key(*id)).map(|(id, ship)| (id.clone(), ship.clone())));
        Ok(crate::cache::replace(path, serde_json::to_vec_pretty(&extra)?)?)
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
}
