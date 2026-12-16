//! Ship catalog: ApeRadar's bundled ships.json plus encyclopedia lookups for new ids.
//! Names stay in English.
use crate::api::Http;
use crate::game::Region;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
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
}

/// An encyclopedia/ships request; Lesta's and the China server have none of their own here: the European and the
/// Asian one answer for them (ships only they have stay unknown).
fn encyclopedia(http: &Http, region: Region, params: &[(&str, &str)]) -> Result<String> {
    let region = match region {
        Region::Ru => Region::Eu,
        Region::Cn => Region::Asia,
        other => other,
    };
    let params: Vec<(&str, &str)> = [("fields", "ship_id,name,nation,tier,type"), ("language", "en")].into_iter().chain(params.iter().copied()).collect();
    http.wg_url(region, "encyclopedia/ships", &params)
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
        Self { ships, cache_file, strength: std::sync::Arc::new(strength) }
    }

    /// Points of win rate the ship stands above its tier and class at low, medium, high skill and for everybody.
    pub fn strength(&self, id: &str) -> Option<[Option<f64>; 4]> {
        self.strength.get(id).copied()
    }

    pub fn get(&self, id: &str) -> Ship {
        match self.ships.get(id) {
            Some(s) => Ship { id: id.into(), name: s.name.clone(), tier: s.tier, kind: s.kind.clone(), nation: s.nation.clone() },
            None => Ship { id: id.into(), name: "Unknown ship".into(), tier: 0, kind: "Unknown".into(), nation: "unknown".into() },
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
    /// written even when nothing was: its age says when this last succeeded.
    pub async fn fill_all(&mut self, http: &Http, region: Region) -> Result<usize> {
        let (mut added, mut page, mut pages) = (0, 1, 1);
        while page <= pages {
            let url = encyclopedia(http, region, &[("limit", "100"), ("page_no", &page.to_string())])?;
            let answer = http.wg_json(&url).await?;
            pages = answer["meta"]["page_total"].as_u64().unwrap_or(1);
            for (id, ship) in answer["data"].as_object().into_iter().flatten() {
                added += self.take(id, ship) as usize;
            }
            page += 1;
        }
        self.save()?;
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
        let file = std::env::temp_dir().join(format!("potato-radar-ships-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&file);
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
        let _ = std::fs::remove_file(file);
    }
}
