//! Results packet of a replay -> `Row`. Columns by client version: resources/results-columns.json.
use super::log::truthy;
use super::{Log, Row};
use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::sync::OnceLock;

pub(crate) const ACCOUNT: usize = 0;
pub(crate) const TEAM: usize = 6;
pub(crate) const SHIP: usize = 7;
const DIVISION: usize = 8;
const ALIVE: usize = 21;
pub(crate) const LIFE: usize = 22;
const KILLS: usize = 32;
const SHOTS_MAIN: usize = 35;

#[derive(Deserialize)]
pub struct Columns {
    len: usize,
    hits_main_ap: usize,
    pub raw_exp: usize,
    pub killer_db_id: usize,
    killer_weapon: usize,
    pub damage: usize,
}

/// The columns of the rows of a replay's results packet (`columns`), by its arena block.
pub fn columns_of(arena: &Value, results: &Value) -> Option<&'static Columns> {
    let len = results["playersPublicInfo"].as_object()?.values().next()?.as_array()?.len();
    columns(&version(arena)?, len)
}

/// Client version of a replay, major and minor: "15.11".
fn version(arena: &Value) -> Option<String> {
    Some(arena["clientVersionFromExe"].as_str()?.split(',').take(2).collect::<Vec<_>>().join("."))
}

fn tables() -> &'static HashMap<String, Columns> {
    static TABLES: OnceLock<HashMap<String, Columns>> = OnceLock::new();
    TABLES.get_or_init(|| serde_json::from_str(include_str!("../../resources/results-columns.json")).expect("results-columns.json"))
}

/// The columns of `version`; for a version the table does not know, or one whose rows are not as long as they should be,
/// those of the newest version with rows of that length. Version first: 485 columns come in two layouts.
pub(crate) fn columns(version: &str, len: usize) -> Option<&'static Columns> {
    let number = |v: &str| v.split('.').map(|x| x.parse::<u32>().unwrap_or(0)).collect::<Vec<_>>();
    let tables = tables();
    tables.get(version).filter(|c| c.len == len).or_else(|| tables.iter().filter(|(_, c)| c.len == len).max_by_key(|(v, _)| number(v)).map(|(_, c)| c))
}

fn weapon(id: &Value) -> String {
    let kind = match id.as_i64().unwrap_or(-1) {
        1 | 2 | 32 => "main",
        4 | 33 => "atba",
        7 | 59 | 60 => "torpedo",
        10 | 11 | 12 | 28 | 41 | 42 | 43 | 52 | 63 | 64 | 65 => "plane",
        18 => "ram",
        27 | 58 => "dbomb",
        17 => "fire",
        20 => "flood",
        _ => return format!("other:{id}"),
    };
    kind.into()
}

/// The recording player's battle as his row of `results` has it; `id` is the replay's name prefix. `Row.log` stays empty.
/// None when the packet has no row for him or its columns are of no known layout.
pub fn row(arena: &Value, results: &Value, id: &str) -> Option<Row> {
    let me = results["accountDBID"].as_i64()?;
    let rows: Vec<&Vec<Value>> = results["playersPublicInfo"].as_object()?.values().filter_map(Value::as_array).collect();
    let int = |r: &[Value], i: usize| r.get(i).and_then(Value::as_i64);
    let num = |r: &[Value], i: usize| r.get(i).and_then(Value::as_f64).unwrap_or(0.0); // null = 0
    let mine = *rows.iter().find(|r| int(r, ACCOUNT) == Some(me))?;
    let version = version(arena)?;
    let c = columns(&version, mine.len())?;
    let team = int(mine, TEAM);
    let ours = |r: &[Value]| int(r, TEAM) == team;
    let division = int(mine, DIVISION).filter(|d| *d != 0);
    let mates = rows.iter().filter(|r| ours(r) && division.is_some() && int(r, DIVISION) == division && int(r, ACCOUNT) != Some(me)).count();
    let mut kills_by = BTreeMap::new();
    for r in rows.iter().filter(|r| int(r, c.killer_db_id) == Some(me)) {
        *kills_by.entry(weapon(r.get(c.killer_weapon).unwrap_or(&Value::Null))).or_insert(0) += 1;
    }
    let alive = |r: &[Value]| r.get(ALIVE).is_some_and(truthy);
    let early = |r: &[Value]| !alive(r) && num(r, LIFE) <= 420.0;
    let count = |mine_side: bool, f: &dyn Fn(&[Value]) -> bool| rows.iter().filter(|r| ours(r) == mine_side && f(r)).count() as u32;
    let winner = results["commonList"][3].as_i64();
    let xp = num(mine, c.raw_exp);
    let results_have_bots = rows.iter().any(|r| int(r, ACCOUNT).is_some_and(|a| a <= 0) || r.get(1).and_then(Value::as_str).is_some_and(crate::arena::is_bot_name));
    if id.len() != 15 || !id.is_ascii() || !crate::arena::recorded_json(arena) || (crate::arena::random_json(arena) && results_have_bots) {
        return None;
    }
    Some(Row {
        id: id.into(),
        start: format!("{}-{}-{}T{}:{}:{}", &id[..4], &id[4..6], &id[6..8], &id[9..11], &id[11..13], &id[13..15]),
        mode: arena["matchGroup"].as_str().unwrap_or_default().into(),
        version,
        map: arena["mapName"].as_str().unwrap_or_default().rsplit('/').next().unwrap_or_default().into(),
        ship: mine.get(SHIP)?.to_string(),
        win: winner.is_some() && winner == team,
        draw: winner == Some(-1),
        duration: num(results["commonList"].as_array()?, 8),
        damage: num(mine, c.damage),
        xp,
        xpw: num(mine, c.raw_exp + 1),
        kills: num(mine, KILLS) as u32,
        alive: alive(mine),
        life: num(mine, LIFE),
        shots: (0..3).map(|i| num(mine, SHOTS_MAIN + i)).sum::<f64>() as u32,
        hits: (0..3).map(|i| num(mine, c.hits_main_ap + i)).sum::<f64>() as u32,
        div: 1 + mates as u8,
        kills_by,
        rank: 1 + count(true, &|r| num(r, c.raw_exp) > xp),
        team_n: count(true, &|_| true),
        left: [count(true, &alive), count(false, &alive)],
        lost7: [count(true, &early), count(false, &early)],
        account: (me > 0).then_some(me),
        region: crate::game::Region::from_account(me),
        name: mine.get(1).and_then(Value::as_str).or_else(|| arena["playerName"].as_str()).filter(|s| !s.is_empty()).map(str::to_owned),
        log: Log::default(),
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;

    /// A row of client 15.11 (550 columns).
    pub(crate) fn player(account: i64, team: i64, division: i64, alive: bool, life: f64) -> Vec<Value> {
        let mut r = vec![json!(0); 550];
        (r[0], r[1], r[6], r[7], r[8], r[21], r[22]) = (json!(account), json!(format!("p{account}")), json!(team), json!(3529455312u64), json!(division), json!(alive), json!(life));
        r
    }

    pub(crate) fn packet(me: i64, winner: i64, rows: Vec<Vec<Value>>) -> Value {
        let rows: serde_json::Map<String, Value> = rows.into_iter().map(|r| (r[0].to_string(), Value::from(r))).collect();
        json!({ "arenaUniqueID": 1, "accountDBID": me, "commonList": [0, 0, 0, winner, 0, 0, 0, 0, 713], "playersPublicInfo": rows })
    }

    pub(crate) fn arena(version: &str) -> Value {
        json!({ "clientVersionFromExe": version, "matchGroup": "pvp", "mapName": "spaces/46_Estuary" })
    }

    /// Me (1) in a division of 3 with 2 and 3, against 4..=6; 4 and 5 sunk by me, one by main guns, one by fire.
    fn battle(winner: i64) -> Value {
        let mut me = player(1, 0, 77, true, 713.0);
        (me[32], me[35], me[36], me[37], me[68], me[69], me[70]) = (json!(2), json!(100), json!(20), json!(5), json!(40), json!(10), Value::Null);
        (me[415], me[416], me[438]) = (json!(1000), json!(1500), json!(140596.0));
        let mut rows = vec![me, player(2, 0, 77, false, 300.0), player(3, 0, 77, true, 713.0), player(7, 0, 0, false, 500.0)];
        rows[1][415] = json!(1200);
        rows[3][415] = Value::Null;
        for (account, weapon, life) in [(4, 1, 200.0), (5, 17, 421.0)] {
            let mut r = player(account, 1, 0, false, life);
            (r[420], r[422]) = (json!(1), json!(weapon));
            rows.push(r);
        }
        let mut other = player(6, 1, 77, true, 713.0); // same division number on the other team
        (other[420], other[422]) = (json!(2), json!(4));
        rows.push(other);
        packet(1, winner, rows)
    }

    #[test]
    fn bot_filled_random_battles_get_no_row() {
        let mut a = arena("15,11,0,1");
        a["playersPerTeam"] = json!(12);
        // 1) Bot in arena header
        let mut a_bot = a.clone();
        a_bot["vehicles"] = json!([{"id": 1, "name": "Player_01", "relation": 0, "shipId": 1}, {"id": 2, "name": ":Bot_01:", "relation": 2, "shipId": 1}]);
        assert!(row(&a_bot, &battle(0), "20261216_000001").is_none());
        // 2) Bot seat in results packet (negative account id or ':' prefix)
        let mut bot_row = player(-1000001, 1, 0, true, 713.0);
        bot_row[1] = json!(":Bot_01:");
        let res_with_bot = packet(1, 0, vec![player(1, 0, 0, true, 713.0), bot_row]);
        assert!(row(&a, &res_with_bot, "20261216_000002").is_none());
    }

    #[test]
    fn only_random_and_ranked_battles_get_a_row() {
        let mode = |group: &str, per_team: Option<u64>| {
            let mut a = arena("15,11,0,1");
            (a["matchGroup"], a["playersPerTeam"]) = (json!(group), json!(per_team));
            row(&a, &battle(0), "20261212_025530").map(|r| r.mode)
        };
        assert_eq!([mode("pvp", Some(12)), mode("ranked", Some(7))], [Some("pvp".into()), Some("ranked".into())]);
        assert_eq!([mode("pvp", Some(1)), mode("cooperative", Some(12)), mode("pve", None)], [None, None, None]);
    }

    #[test]
    fn one_battle_from_its_results() {
        let row = row(&arena("15,11,0,13699633"), &battle(0), "20261212_025530").unwrap();
        assert_eq!((row.start.as_str(), row.mode.as_str(), row.version.as_str(), row.map.as_str(), row.ship.as_str()), ("2026-12-12T02:55:30", "pvp", "15.11", "46_Estuary", "3529455312"));
        assert_eq!((row.win, row.draw, row.duration, row.damage, row.xp, row.xpw), (true, false, 713.0, 140596.0, 1000.0, 1500.0));
        assert_eq!((row.kills, row.alive, row.life, row.shots, row.hits, row.div), (2, true, 713.0, 125, 50, 3));
        assert_eq!(row.kills_by, BTreeMap::from([("main".into(), 1), ("fire".into(), 1)]));
        assert_eq!((row.rank, row.team_n, row.left, row.lost7), (2, 4, [2, 1], [1, 1]));
        assert_eq!(row.log, Log::default());

        let lost = super::row(&arena("15,11,0,1"), &battle(1), "20261212_025530").unwrap();
        assert_eq!((lost.win, lost.draw), (false, false));
        let draw = super::row(&arena("15,11,0,1"), &battle(-1), "20261212_025530").unwrap();
        assert_eq!((draw.win, draw.draw), (false, true));
        assert!(super::row(&arena("15,11,0,1"), &packet(9, 0, vec![player(1, 0, 0, true, 1.0)]), "20261212_025530").is_none());
    }

    #[test]
    fn columns_by_version_then_by_length() {
        assert_eq!(columns("15.11", 550).unwrap().damage, 438);
        assert_eq!(columns("16.0", 550).unwrap().damage, 438); // a newer client, same layout
        assert_eq!(columns("13.10", 485).unwrap().damage, 412);
        assert_eq!(columns("15.11", 485).unwrap().damage, 411); // the newest of the 485s
        assert!(columns("15.11", 551).is_none());
        let mut row = player(1, 0, 0, true, 1.0);
        row.push(json!(0));
        assert!(super::row(&arena("15,11,0,1"), &packet(1, 0, vec![row]), "20261212_025530").is_none());
    }
}
