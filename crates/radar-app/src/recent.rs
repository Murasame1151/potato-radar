//! The recent-battles page ("战绩", "历史") without the drawing: what `GET /recent` answers and every string,
//! number, level and order the page shows, ported from the approved prototype (`mock4.template.html`, the last
//! `<script>`). Widths are what the prototype's container queries measure: the right pane less its left padding
//! (window width − 306); heights are the window's. The section titles' tips are in assets/tips.json.
mod format;
mod levels;
mod page;
mod spread;
mod tables;
#[cfg(test)]
mod tests;
mod tips;
mod verdicts;
use crate::battle::{int, lean, map_name, mmss, pct};
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap};
pub use format::*;
pub use levels::*;
pub use page::*;
pub use spread::*;
pub use tables::*;
pub use tips::*;
pub use verdicts::*;

#[derive(Deserialize, Clone, Default, Debug, PartialEq, Eq)]
#[serde(default)]
pub struct Account {
    pub id: i64,
    pub region: String,
    pub name: String,
}

/// Short Chinese label for a server region (`ASIA` -> `亚服`, etc.).
pub fn region_short(code: &str) -> &'static str {
    match code {
        "ASIA" => "亚服",
        "EU" => "欧服",
        "NA" => "美服",
        "RU" => "俄服",
        "CN" => "国服",
        _ => "",
    }
}

#[derive(Deserialize, Clone, Default, Debug)]
#[serde(default)]
pub struct Answer {
    pub summary: Summary,
    pub battles: BTreeMap<String, Brief>,
    pub ships: HashMap<String, ShipInfo>,
    pub portrait: crate::review::Portrait,
    pub accounts: Vec<Account>,
    pub account: Option<i64>,
    /// Local time, `2026-12-12T04:30:00`.
    pub now: String,
    pub syncing: bool,
    pub sync: Option<Sync>,
    pub import: Option<Import>,
    /// How the last import since the server started ended; the 设置 row says it.
    pub import_last: Option<ImportLast>,
    /// Replays of battles before this moment are not read until 导入录像 (`radar_core::recent::store::UNREAD_BEFORE`).
    pub unread_before: Option<String>,
}

#[derive(Deserialize, Clone, Copy, Default, Debug, PartialEq)]
#[serde(default)]
pub struct ImportLast {
    pub filled: u32,
    pub skipped: u32,
    pub left: u32,
}

#[derive(Deserialize, Clone, Copy, Default, Debug)]
#[serde(default)]
pub struct Sync {
    pub done: u32,
    pub total: u32,
}

/// Progress of a replay import: reading replays (`parse`), then filling in win-rate curves (`fill`).
#[derive(Deserialize, Clone, Default, Debug, PartialEq)]
#[serde(default)]
pub struct Import {
    pub phase: String,
    pub done: u32,
    pub total: u32,
    pub waiting: Vec<String>,
}

#[derive(Deserialize, Clone, Default, Debug)]
#[serde(default)]
pub struct Summary {
    /// `today`, `3d`, `7d`; `None` for a period without battles.
    pub periods: BTreeMap<String, Option<Card>>,
    /// `2026-12-11` -> its card, oldest first.
    pub days: BTreeMap<String, Card>,
    pub verdicts: BTreeMap<String, String>,
}

/// Averages of a set of battles. `win`, `survive` and `hit` are percent; `dr` and `fr` are ratios to the ship's average.
#[derive(Deserialize, Clone, Default, Debug)]
#[serde(default)]
pub struct Group {
    pub battles: u32,
    pub wins: u32,
    pub win: f64,
    pub pr: Option<f64>,
    pub damage: f64,
    pub xp: f64,
    pub xpw: f64,
    pub dr: Option<f64>,
    pub fr: Option<f64>,
    pub kills: f64,
    pub survive: f64,
    pub hit: Option<f64>,
}

#[derive(Deserialize, Clone, Default, Debug)]
#[serde(default)]
pub struct Card {
    #[serde(flatten)]
    pub total: Group,
    pub kd: Option<f64>,
    pub from: String,
    pub to: String,
    /// "1", "2", "3": division size.
    pub div: BTreeMap<String, Group>,
    /// In the default order: played well and played a lot first.
    pub ships: Vec<ShipRow>,
    pub weapons: BTreeMap<String, u32>,
    pub kills_total: u32,
    /// How the rooms leaned, over the battles the app logged.
    pub lean: Option<Lean>,
    pub wo_n: u32,
    pub verdict: String,
    /// Oldest first.
    pub rows: Vec<Brief>,
}

#[derive(Deserialize, Clone, Default, Debug)]
#[serde(default)]
pub struct ShipRow {
    pub ship: String,
    #[serde(flatten)]
    pub g: Group,
}

/// One battle. The chances (`wo`, `with`, `margin`, `p5`, `pmin`, `pmax`) are 0..1 and `None` when the app did not log it;
/// `team_n` .. `dr` are `None` / 0 in answers from before they were added.
#[derive(Deserialize, Clone, Default, Debug)]
#[serde(default)]
pub struct Brief {
    pub id: String,
    pub ship: String,
    /// `hh:mm`
    pub t: String,
    pub win: u8,
    pub map: String,
    pub damage: f64,
    pub kills: u32,
    pub rank: u32,
    pub wo: Option<f64>,
    pub with: Option<f64>,
    pub margin: Option<f64>,
    pub p5: Option<f64>,
    pub pmin: Option<f64>,
    pub pmax: Option<f64>,
    pub v: String,
    pub div: u8,
    pub alive: bool,
    pub life: f64,
    /// The day it counts for, `2026-12-11`.
    pub day: String,
    pub team_n: Option<u32>,
    pub duration: Option<f64>,
    /// Ships afloat at the end, and sunk in the first 7 minutes: own side, other side.
    pub left: Option<[u32; 2]>,
    pub lost7: Option<[u32; 2]>,
    pub hits: u32,
    pub shots: u32,
    /// Base experience without the winners' bonus; `None` in answers from before it was added.
    pub xp: Option<f64>,
    pub xpw: f64,
    pub dr: Option<f64>,
}

#[derive(Deserialize, Clone, Default, Debug)]
#[serde(default)]
pub struct ShipInfo {
    pub name: String,
    pub tier: u8,
    pub kind: String,
    pub nation: String,
}

pub fn parse(json: &str) -> serde_json::Result<Answer> {
    serde_json::from_str(json)
}

/// Chinese from the app's name table, else the English name from the answer, else the id.
pub fn ship_name(id: &str, ships: &HashMap<String, ShipInfo>, zh: bool) -> String {
    let en = ships.get(id).map(|s| s.name.as_str()).filter(|n| !n.is_empty());
    crate::battle::local_ship_name(id, zh).or(en).unwrap_or(id).to_string()
}

const ROMAN: [&str; 12] = ["", "I", "II", "III", "IV", "V", "VI", "VII", "VIII", "IX", "X", "★"];
/// `VIII`, `★` for 11, "" when unknown.
pub fn tier(t: u8) -> &'static str {
    ROMAN.get(t as usize).copied().unwrap_or("")
}
/// A ship row's tip title: `VIII 俾斯麦41`.
pub fn ship_title(t: u8, name: &str) -> String {
    if tier(t).is_empty() { name.to_string() } else { format!("{} {name}", tier(t)) }
}
