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

#[derive(Deserialize)]
pub struct Columns {
    len: usize,
    hits_main_ap: usize,
    pub raw_exp: usize,
    pub killer_db_id: usize,
    killer_weapon: usize,
    pub damage: usize,
    // WG's are the same in every version; Lesta 26.12 has its own
    #[serde(default = "wg_alive")]
    pub alive: usize,
    #[serde(default = "wg_life")]
    pub life: usize,
    #[serde(default = "wg_kills")]
    kills: usize,
    #[serde(default = "wg_shots_main")]
    shots_main: usize,
    /// Lesta: the public rows have no damage, shots or hits; `damage`, `shots_main` and `hits_main_ap` are of the user's
    /// own full row, `fullDataList`, whose first columns are his public row's.
    #[serde(default)]
    pub own_full: bool,
    /// With `own_full`, how long that full row is.
    #[serde(default)]
    pub full_len: usize,
}

/// With `own_full`, the user's full row of `results`; None when it is missing or not `full_len` long (columns moved in a
/// version this table does not know).
pub fn full_row<'a>(c: &Columns, results: &'a Value) -> Option<&'a [Value]> {
    results["fullDataList"].as_array().map(Vec::as_slice).filter(|r| c.own_full && r.len() == c.full_len)
}

fn wg_alive() -> usize {
    21
}
fn wg_life() -> usize {
    22
}
fn wg_kills() -> usize {
    32
}
fn wg_shots_main() -> usize {
    35
}

/// The columns of the rows of a replay's results packet (`columns`), by its arena block.
pub fn columns_of(arena: &Value, results: &Value) -> Option<&'static Columns> {
    let len = results["playersPublicInfo"].as_object()?.values().next()?.as_array()?.len();
    columns(&version(arena)?, len, crate::live::lesta::is(arena))
}

/// Client version of a replay, major and minor: "15.11".
fn version(arena: &Value) -> Option<String> {
    Some(arena["clientVersionFromExe"].as_str()?.split(',').take(2).collect::<Vec<_>>().join("."))
}

fn tables() -> &'static HashMap<String, Columns> {
    static TABLES: OnceLock<HashMap<String, Columns>> = OnceLock::new();
    TABLES.get_or_init(|| serde_json::from_str(include_str!("../../resources/results-columns.json")).expect("results-columns.json"))
}

/// `(alive, life)` columns when every known layout of rows `len` long agrees on them; None when no layout has that
/// length or layouts of that length put them in different places.
pub(crate) fn alive_life_by_len(len: usize) -> Option<(usize, usize)> {
    let mut pairs = tables().values().filter(|c| c.len == len).map(|c| (c.alive, c.life));
    let first = pairs.next()?;
    pairs.all(|p| p == first).then_some(first)
}

/// The columns of `version` in the same server family (`own_full == lesta`); for a version the table does not know,
/// or one whose rows are not as long as they should be (or belong to the other server), those of the newest version
/// with rows of that length in the same server family. Version first: 485 columns come in two layouts.
pub(crate) fn columns(version: &str, len: usize, lesta: bool) -> Option<&'static Columns> {
    let number = |v: &str| v.split('.').map(|x| x.parse::<u32>().unwrap_or(0)).collect::<Vec<_>>();
    let tables = tables();
    tables
        .get(version)
        .filter(|c| c.len == len && c.own_full == lesta)
        .or_else(|| tables.iter().filter(|(_, c)| c.len == len && c.own_full == lesta).max_by_key(|(v, _)| number(v)).map(|(_, c)| c))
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
    let c = columns(&version, mine.len(), crate::live::lesta::is(arena))?;
    let full = if c.own_full { full_row(c, results)? } else { mine.as_slice() };
    let team = int(mine, TEAM);
    let ours = |r: &[Value]| int(r, TEAM) == team;
    let division = int(mine, DIVISION).filter(|d| *d != 0);
    let mates = rows.iter().filter(|r| ours(r) && division.is_some() && int(r, DIVISION) == division && int(r, ACCOUNT) != Some(me)).count();
    let mut kills_by = BTreeMap::new();
    for r in rows.iter().filter(|r| int(r, c.killer_db_id) == Some(me)) {
        *kills_by.entry(weapon(r.get(c.killer_weapon).unwrap_or(&Value::Null))).or_insert(0) += 1;
    }
    let alive = |r: &[Value]| r.get(c.alive).is_some_and(truthy);
    let early = |r: &[Value]| !alive(r) && num(r, c.life) <= 420.0;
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
        damage: num(full, c.damage),
        xp,
        xpw: num(mine, c.raw_exp + 1),
        kills: num(mine, c.kills) as u32,
        alive: alive(mine),
        life: num(mine, c.life),
        shots: (0..3).map(|i| num(full, c.shots_main + i)).sum::<f64>() as u32,
        hits: (0..3).map(|i| num(full, c.hits_main_ap + i)).sum::<f64>() as u32,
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
        json!({ "clientVersionFromExe": version, "clientVersionFromXml": version, "matchGroup": "pvp", "mapName": "spaces/46_Estuary" })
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
    fn only_random_ranked_and_clan_battles_get_a_row() {
        let mode = |group: &str, per_team: Option<u64>| {
            let mut a = arena("15,11,0,1");
            (a["matchGroup"], a["playersPerTeam"]) = (json!(group), json!(per_team));
            row(&a, &battle(0), "20261212_025530").map(|r| r.mode)
        };
        assert_eq!(
            [mode("pvp", Some(12)), mode("ranked", Some(7)), mode("clan", Some(7))],
            [Some("pvp".into()), Some("ranked".into()), Some("clan".into())]
        );
        assert_eq!(
            [
                mode("pvp", Some(1)),
                mode("training", Some(12)),
                mode("cooperative", Some(12)),
                mode("pve", None),
                mode("event", Some(12)),
                mode("brawl", Some(7)),
            ],
            [None, None, None, None, None, None]
        );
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

    /// Every finished random battle in `LESTA_REPLAYS` gives a row as the game and the decoded stream have it: the end
    /// the game recorded, the ship, the user's own damage, experience, and when he was sunk.
    #[test]
    #[ignore = "reads Lesta replays: LESTA_REPLAYS=<folder>"]
    fn real_lesta_replays_give_rows() {
        use crate::live::{replay, Decoder, Defs};
        let Some(dir) = std::env::var_os("LESTA_REPLAYS").map(std::path::PathBuf::from) else {
            return eprintln!("skipped: no LESTA_REPLAYS");
        };
        let defs_dir = std::path::Path::new(&std::env::var("LOCALAPPDATA").unwrap()).join("potato-radar/model/export/defs");
        let mut files: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()).filter(|p| replay::is_replay(p)).collect();
        files.sort();
        let (mut rows, mut sighted) = (0, 0);
        for file in &files {
            let (arena, stream) = replay::read(file).unwrap();
            let name = file.file_name().unwrap().to_string_lossy().into_owned();
            let (Some(results), true) = (replay::results(&stream), crate::arena::human_random_json(&arena)) else { continue };
            let row = row(&arena, &results, &name[..15]).unwrap_or_else(|| panic!("{name}: no row"));
            rows += 1;
            // the game's own end where the stream has it, else the results'
            let end = replay::decoded_outcome(&defs_dir, &arena, &stream).or_else(|| replay::outcome(&results)).unwrap();
            let mut d = Decoder::new(Defs::load(&defs_dir, arena["clientVersionFromXml"].as_str().unwrap()).unwrap());
            let mut pos = 0;
            while let Some(p) = replay::next_packet(&stream, &mut pos) {
                let _ = d.packet(p.kind, p.data);
            }
            let me = d.me().unwrap();
            // the seen table: the user's damage as the row's, some enemies', no ally's
            let mut told = results.clone();
            crate::live::lesta::add_sighted(&defs_dir, &arena, &stream, &mut told);
            let seen = crate::seen::battle(&arena, &told, &name[..15]).unwrap();
            let mine = seen.players.iter().find(|p| Some(p.account) == me.account).unwrap();
            assert_eq!(mine.damage, Some(row.damage as u32), "{name}");
            assert!(seen.players.iter().filter(|p| p.ally && Some(p.account) != me.account).all(|p| p.damage.is_none()), "{name}");
            sighted += seen.players.iter().filter(|p| !p.ally && p.damage.is_some()).count();
            assert_eq!((row.win, row.draw), (end.0 == "win", end.0 == "draw"), "{name}");
            assert_eq!(row.ship, me.ship.unwrap().to_string(), "{name}");
            let mine = &results["playersPublicInfo"][results["accountDBID"].to_string()];
            assert_eq!((row.xp, row.xpw), (mine[31].as_f64().unwrap(), mine[32].as_f64().unwrap()), "{name}");
            // xp with the win bonus is half as much again on a win (2026-12-18, 25 battles)
            assert_eq!(row.xpw == row.xp, !row.win, "{name}");
            // the player left before his first damage report (one, at 83 s): the stream does not see the rest
            let Some(own) = d.own_damage().map(|o| o as f64) else {
                eprintln!("{name}: left early, damage {} alive {} life {}", row.damage, row.alive, row.life);
                continue;
            };
            assert!((row.damage - own).abs() <= 0.01 * own, "{name}: damage {} decoded {own}", row.damage);
            assert_eq!(row.alive, d.sunk(me).is_none(), "{name}");
            match d.sunk(me) {
                Some(sunk) => assert!((row.life - sunk as f64).abs() <= 10.0, "{name}: life {} sunk at {sunk}", row.life),
                None => assert!((row.life - row.duration).abs() <= 10.0, "{name}: life {} battle {}", row.life, row.duration),
            }
            assert!(row.shots > 0 && row.hits <= row.shots, "{name}");
            eprintln!("{name}: {} {} dmg {} ({own} decoded) xp {} kills {} alive {} life {} shots {} hits {}", row.ship, if row.win { "win" } else { "loss" }, row.damage, row.xp, row.kills, row.alive, row.life, row.shots, row.hits);
        }
        assert!(rows > 0 && sighted > 0, "no finished random battle in {}", dir.display());
        eprintln!("{rows} rows; {sighted} enemies with their damage in the seen table");
    }

    #[test]
    fn columns_by_version_then_by_length() {
        assert_eq!(columns("15.11", 550, false).unwrap().damage, 438);
        assert_eq!(columns("16.0", 550, false).unwrap().damage, 438); // a newer client, same layout
        assert_eq!(columns("13.10", 485, false).unwrap().damage, 412);
        assert_eq!(columns("15.11", 485, false).unwrap().damage, 411); // the newest of the 485s
        assert!(columns("15.11", 551, false).is_none());
        let mut row = player(1, 0, 0, true, 1.0);
        row.push(json!(0));
        assert!(super::row(&arena("15,11,0,1"), &packet(1, 0, vec![row]), "20261212_025530").is_none());
    }

    #[test]
    fn audit_b18_24_a_layout_never_falls_back_across_servers() {
        let wg_arena = |v: &str| json!({ "clientVersionFromExe": v, "clientVersionFromXml": v });
        let pkt = |len: usize| json!({ "playersPublicInfo": { "1": vec![0; len] } });
        assert!(columns("16.0", 124, false).is_none());
        assert!(columns("15.11", 124, false).is_none());
        assert!(columns_of(&wg_arena("16,0,0,1"), &pkt(124)).is_none());

        let lesta = columns("27.1", 124, true).unwrap();
        assert!(lesta.own_full && lesta.alive == 29 && lesta.life == 20);
        let lesta_of = columns_of(&wg_arena("27,1,0,1"), &pkt(124)).unwrap();
        assert!(lesta_of.own_full && lesta_of.alive == 29 && lesta_of.life == 20);

        assert!(columns("27.1", 550, true).is_none());
        assert!(columns_of(&wg_arena("27,1,0,1"), &pkt(550)).is_none());

        let wg = columns("16.0", 550, false).unwrap();
        assert!(!wg.own_full && wg.damage == 438);
        let wg_of = columns_of(&wg_arena("16,0,0,1"), &pkt(550)).unwrap();
        assert!(!wg_of.own_full && wg_of.damage == 438);
    }

    #[test]
    fn audit_b18_26_an_exact_version_of_the_other_server_is_no_layout() {
        let pkt = |len: usize| json!({ "playersPublicInfo": { "1": vec![0; len] } });
        // Exact Lesta version with WG Xml (or missing Xml) and 124-column rows -> None
        assert!(columns("26.12", 124, false).is_none());
        assert!(columns_of(&json!({ "clientVersionFromExe": "26,12,0,8873943", "clientVersionFromXml": "15,11,0,1" }), &pkt(124)).is_none());
        assert!(columns_of(&json!({ "clientVersionFromExe": "26,12,0,8873943" }), &pkt(124)).is_none());
        // Exact WG version with Lesta Xml and 550-column rows -> None
        assert!(columns("15.11", 550, true).is_none());
        assert!(columns_of(&json!({ "clientVersionFromExe": "15,11,0,1", "clientVersionFromXml": "26,12,0,8873943" }), &pkt(550)).is_none());
        // Both Lesta -> Lesta layout
        let lesta = columns("26.12", 124, true).unwrap();
        assert!(lesta.own_full && lesta.alive == 29 && lesta.life == 20);
        let lesta_of = columns_of(&json!({ "clientVersionFromExe": "26,12,0,8873943", "clientVersionFromXml": "26,12,0,8873943" }), &pkt(124)).unwrap();
        assert!(lesta_of.own_full && lesta_of.alive == 29 && lesta_of.life == 20);
        // WG version -> WG layout as before
        let wg = columns("15.11", 550, false).unwrap();
        assert!(!wg.own_full && wg.damage == 438);
        let wg_of = columns_of(&json!({ "clientVersionFromExe": "15,11,0,1", "clientVersionFromXml": "15,11,0,1" }), &pkt(550)).unwrap();
        assert!(!wg_of.own_full && wg_of.damage == 438);
    }

    /// Lesta's full row only at the length the table knows (blind review 2026-12-18: any length was read).
    #[test]
    fn audit_b18_5_a_lesta_row_needs_its_full_row_at_the_known_length() {
        let mut a = arena("26,12,0,8873943");
        a["playersPerTeam"] = json!(12);
        let packet_with = |full: Option<Vec<Value>>| {
            let mut r = vec![json!(0); 124];
            (r[0], r[1], r[6], r[7], r[20], r[29], r[31]) = (json!(1), json!("p1"), json!(0), json!(3529455312u64), json!(713.0), json!(true), json!(1000));
            let mut pkt = json!({ "arenaUniqueID": 1, "accountDBID": 1, "commonList": [0, 0, 0, 0, 0, 0, 0, 0, 713], "playersPublicInfo": { "1": r } });
            if let Some(f) = full {
                pkt["fullDataList"] = Value::from(f);
            }
            pkt
        };
        let full_of = |len: usize| {
            let mut f = vec![json!(0); len];
            if len > 208 {
                (f[127], f[163], f[206]) = (json!(41109), json!(100), json!(30));
            }
            f
        };
        assert!(row(&a, &packet_with(Some(full_of(0))), "20261216_120000").is_none());
        assert!(row(&a, &packet_with(Some(full_of(601))), "20261216_120000").is_none());
        assert!(row(&a, &packet_with(Some(full_of(603))), "20261216_120000").is_none());
        assert!(row(&a, &packet_with(None), "20261216_120000").is_none());
        let r = row(&a, &packet_with(Some(full_of(602))), "20261216_120000").unwrap();
        assert_eq!((r.damage, r.shots, r.hits), (41109.0, 100, 30));
    }

    /// main's e8c2070 test of a whole Lesta battle, on this branch's rule that the row needs the full row.
    #[test]
    fn lesta_battle_from_its_results() {
        let player_lesta = |account: i64, team: i64, division: i64, alive: bool, life: f64| {
            let mut r = vec![json!(0); 124];
            (r[0], r[1], r[6], r[7], r[8], r[20], r[29]) = (json!(account), json!(format!("p{account}")), json!(team), json!(3529455312u64), json!(division), json!(life), json!(alive));
            r
        };
        let mut me = player_lesta(1, 0, 77, true, 713.0);
        (me[26], me[31], me[32]) = (json!(2), json!(1000), json!(1500));
        let mut rows = vec![me, player_lesta(2, 0, 77, false, 300.0), player_lesta(3, 0, 0, true, 713.0)];
        rows[1][31] = json!(1200);
        let mut e1 = player_lesta(4, 1, 0, false, 200.0);
        (e1[37], e1[39]) = (json!(1), json!(1));
        let mut e2 = player_lesta(5, 1, 0, false, 421.0);
        (e2[37], e2[39]) = (json!(1), json!(17));
        rows.push(e1);
        rows.push(e2);
        let mut results = packet(1, 0, rows);
        let mut a = arena("26,12,0,8873943");
        a["playersPerTeam"] = json!(12);

        assert!(row(&a, &results, "20261216_120000").is_none(), "no fullDataList: no row (b18-5)");

        let mut fdl = vec![json!(0); 602];
        fdl[127] = json!(140596);
        (fdl[163], fdl[164], fdl[165]) = (json!(100), json!(20), json!(5));
        (fdl[206], fdl[207], fdl[208]) = (json!(40), json!(10), json!(0));
        results["fullDataList"] = Value::Array(fdl);
        let r = row(&a, &results, "20261216_120000").unwrap();
        assert_eq!((r.win, r.damage, r.xp, r.xpw), (true, 140596.0, 1000.0, 1500.0));
        assert_eq!((r.kills, r.alive, r.life, r.shots, r.hits, r.div), (2, true, 713.0, 125, 50, 2));
        assert_eq!(r.kills_by, BTreeMap::from([("main".into(), 1), ("fire".into(), 1)]));
        assert_eq!((r.rank, r.team_n, r.left, r.lost7), (2, 3, [2, 0], [1, 1]));
    }
}
