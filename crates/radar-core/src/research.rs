#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn map_context_is_bounded_and_spawn_codes_are_not_ship_positions() {
        let mut h = json!({"mapId":6,"mapName":"spaces/ocean","mapBorder":"10x10_brawl","spawnLocations":{"0":"UP_LEFT","1":"DOWN_RIGHT"},
            "gameTypeGameParamId":76,"scenarioUiCategoryId":0});
        let m = metadata(&h, "1", "2");
        assert_eq!(m["spawn_locations_raw"], json!(["UP_LEFT", "DOWN_RIGHT"]));
        assert_eq!(m["map_border_raw"], "10x10_brawl");
        assert_eq!(m["game_type_param_id"], 76);
        assert_eq!(m["scenario_ui_category_id"], 0);
        h["spawnLocations"]["0"] = "secret".into();
        h["mapBorder"] = "x".repeat(97).into();
        let m = metadata(&h, "1", "2");
        assert!(m["spawn_locations_raw"].is_null() && m["map_border_raw"].is_null());
    }
    #[test]
    fn upload_reduction_never_rewrites_staked_frames_or_results() {
        let data = json!({"ship_state":{"motion":[[2,3000,1,"x".repeat(5000)]],"health":[[3,3200,2,1,55]]},"combat_events":{}});
        let head = json!({"battle":{"map":"a"},"research":{"battle_meta":{"schema_version":1},"time_deltas":true,
            "inputs":[{"margin":0.77}],"quality":{},"observations":encode_observations(data).unwrap()}});
        let log = format!(
            "{head}\n{{\"live\":{{\"p\":0.44}},\"stake\":\"01\"}}\n{{\"stake\":\"02\"}}\n{{\"live\":{{\"settled\":true,\"result\":\"win\"}}}}\n"
        );
        let pack = crate::log_pack::pack(log.as_bytes()).unwrap();
        let small = reduce_for_upload(&pack).unwrap();
        let original = crate::log_pack::unpack(&pack).unwrap();
        let after = crate::log_pack::unpack(&small).unwrap();
        assert_eq!(original.splitn(2, |b| *b == b'\n').nth(1), after.splitn(2, |b| *b == b'\n').nth(1));
        let r = read(&after).unwrap();
        assert_eq!(r["quality"]["channels"]["motion"]["reason"], "upload_bytes");
        assert_eq!(r["inputs"][0]["margin"], 0.77);
        assert_eq!(r["ship_state"]["health"][0][4], 55);
        assert!(crate::seal::closed(&small));
        assert!(read(&original).unwrap()["quality"]["truncated"].is_null());
        assert!(reduce_for_upload(&pack[..pack.len() / 2]).is_none());
        assert!(crate::upload::seal_for_upload(&crate::log_pack::pack(b"{}\n").unwrap()).is_none());
    }
    #[test]
    fn a_second_limit_preserves_the_first_channel_boundary() {
        let mut q = json!({"channels":{"motion":{"reason":"reserved","truncated":true,"truncated_at_sec":300}}});
        let mut data = json!({"ship_state":{"motion":[[10,1000,1]]},"combat_events":{}});
        assert_eq!(shed(&mut data, &mut q, &["motion"], "upload_bytes"), Some(true));
        assert_eq!(q["channels"]["motion"]["reason"], "reserved");
        assert_eq!(q["channels"]["motion"]["truncated_at_sec"], 300);
        assert_eq!(q["channels"]["motion"]["omitted_reason"], "upload_bytes");
    }

    #[test]
    fn known_broken_results_are_distinct_from_an_unknown_layout() {
        let mut raw = json!({"clientVersionFromXml":"15,11,0,1","clientVersionFromExe":"15,11,0,1"});
        let invalid = result_labels(&raw, &json!({"commonList":[]}), &HashMap::new());
        assert_eq!(invalid["label_issue"], "invalid_rows");
        raw["clientVersionFromExe"] = json!("16,11,0,1");
        let unknown = result_labels(&raw, &json!({}), &HashMap::new());
        assert_eq!(unknown["schema_layout"], "unsupported");
    }

    #[test]
    fn encoding_pressure_preserves_health_and_kills_before_motion() {
        let mut quality = json!({});
        let data = json!({"ship_state":{"motion":[[10,30000,1,"x".repeat(1200)]],"health":[[11,31000,2,1,0]]},
                        "combat_events":{"deaths":[[11,31000,3,2,1,7,10.0]]}});
        let encoded = encode_with_limit(data, &mut quality, 512).unwrap();
        let mut recovered: Value = serde_json::from_str(&encoded).unwrap();
        deltas(&mut recovered, true).unwrap();
        assert_eq!(recovered["ship_state"]["health"][0][4], 0);
        assert_eq!(recovered["combat_events"]["deaths"][0][4], 1);
        assert_eq!(quality["channels"]["motion"]["reason"], "observation_bytes");
        assert_eq!(quality["channels"]["motion"]["truncated_at_sec"], 10);
        assert_eq!(quality["truncated"], true);
    }

    #[test]
    fn audit_x19_cb6_null_labels_allow_replay_fallback() {
        let mut log = json!({"research":{"battle_meta":{"schema_version":1},"quality":{}},"research_replay":null});
        let r = read(log.to_string().as_bytes()).unwrap();
        assert_eq!(r["quality"]["channels"]["results"]["reason"], "no_settlement");
        log["research"]["labels"] = Value::Null;
        log["research_replay"] = json!({"battle_meta":{"arena_id":"42"}});
        assert_eq!(read(log.to_string().as_bytes()).unwrap()["battle_meta"]["arena_id"], "42");
    }

    #[test]
    fn old_unknown_and_missing_results_are_not_empty_matrices() {
        assert!(read(b"{}\n").is_none());
        let log = json!({"research":{"battle_meta":{"schema_version":1},"quality":{"capture_end":"not_finalized"}}});
        let r = read(log.to_string().as_bytes()).unwrap();
        assert_eq!(r["quality"]["channels"]["interactions"]["reason"], "no_settlement");
        assert!(r["quality"]["channels"]["results"]["supported"].is_null());
    }
    #[test]
    fn audit_x19_ca4_labels_require_a_unique_matching_recorder() {
        let dir = std::env::temp_dir().join(format!("radar-perspective-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let dirs = std::slice::from_ref(&dir);
        let id = "20261218_000102";
        let file = dir.join(format!("{id}_ship.wowsreplay"));
        let arena = json!({"dateTime":"18.12.2026 00:01:02","clientVersionFromXml":"15,11,0,123",
            "vehicles":[{"name":"me","relation":0,"shipId":9},{"name":"ally","relation":1,"shipId":8}]});
        let result = json!({"accountDBID":7,"arenaUniqueID":123});
        std::fs::write(&file, replay::with_results(&arena, &result)).unwrap();
        let head = json!({"battle":{"allies":{"players":[{"is_self":true,"account_id":"7","name":"me","ship":{"id":"9"}}]},
            "enemies":{"players":[]}},"research":{"battle_meta":{"schema_version":1,
            "local_date_time":arena["dateTime"],"game_version_xml":arena["clientVersionFromXml"]},
            "roster":[{"seat_id":1,"is_self":true,"account_id":7},{"seat_id":2,"is_self":false,"account_id":8}]}});
        let joined = |head: &Value| {
            let log = head.to_string();
            let line = settled_line(log.as_bytes(), "{}", &file, &arena, &result).unwrap();
            (line.contains("perspective_account_id"), supplement(log.as_bytes(), id, dirs).is_some())
        };
        assert_eq!(joined(&head), (true, true));
        let mut missing = head.clone();
        missing["research"]["roster"][0]["is_self"] = Value::Null;
        assert!(labels(&file, &arena, &result, &missing["research"]["roster"]).is_none());
        assert_eq!(joined(&missing), (false, false));
        let mut multiple = head.clone();
        multiple["research"]["roster"][1]["is_self"] = true.into();
        assert_eq!(joined(&multiple), (false, false));
        for field in ["name", "ship", "account_id"] {
            let mut wrong = head.clone();
            wrong["battle"]["allies"]["players"][0][field] = match field {
                "name" => json!("ally"),
                "ship" => json!({"id":"8"}),
                _ => json!("8"),
            };
            assert_eq!(joined(&wrong), (false, false));
        }
        crate::own::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn settlement_requires_a_known_date_and_the_observed_version() {
        let m = json!({"local_date_time":"18.12.2026 00:01:02","game_version_xml":"15,11,0,123"});
        let mut a = json!({"dateTime":"18.12.2026 00:01:02","clientVersionFromXml":"15,11,0,123"});
        assert!(matches_header(&m, &a));
        a["clientVersionFromXml"] = json!("15,10,0,123");
        assert!(!matches_header(&m, &a));
        assert!(!matches_header(&Value::Null, &Value::Null));
    }

    #[test]
    fn time_deltas_are_lossless_and_checked() {
        let rows = json!({"ship_state":{"health":[[null,200,3,1,200],[0,300,4,1,0],[1,250,5,1,null],[null,0,6,1,0]]},"combat_events":{}});
        let mut data = rows.clone();
        deltas(&mut data, false).unwrap();
        assert_eq!(data["ship_state"]["health"][2][1], -50);
        deltas(&mut data, true).unwrap();
        assert_eq!(data, rows);
        data["ship_state"]["health"][1][1] = json!(i64::MAX);
        assert!(deltas(&mut data, true).is_none());
        data["ship_state"]["health"] = json!([[0, 1]]);
        assert!(deltas(&mut data, true).is_none());
    }

    #[test]
    #[ignore = "RADAR_COMPARE_REPLAYS includes operations and incomplete battles, RADAR_MODELS has defs"]
    fn late_headers_and_missing_settlements() {
        let list = std::fs::read_to_string(std::env::var_os("RADAR_COMPARE_REPLAYS").unwrap()).unwrap();
        let defs = std::path::PathBuf::from(std::env::var_os("RADAR_MODELS").unwrap()).join("defs");
        let (mut ops, mut missing) = (0, 0);
        for path in list.lines().map(Path::new) {
            let (arena, stream) = replay::read(path).unwrap();
            let op = arena["matchGroup"] == "pve";
            if !op && replay::results(&stream).is_some() {
                continue;
            }
            let id = path.file_name().unwrap().to_str().unwrap().get(..15).unwrap();
            assert!(crate::history::is_id(id));
            let mut d = crate::live::Decoder::new(crate::live::Defs::load(&defs, arena["clientVersionFromXml"].as_str().unwrap()).unwrap());
            d.enable_research();
            let mut f = replay::Follower::new(d);
            assert!(f.feed(&stream) > 0);
            let trace = f.decoder.take_research().unwrap();
            let me = arena["vehicles"].as_array().unwrap().iter().find(|v| v["relation"] == 0).unwrap();
            let log = json!({"battle":{"allies":{"players":[{"name":me["name"],"ship":{"id":me["shipId"]},"is_self":true}]},"enemies":{"players":[]}},
               "research":{"battle_meta":{"schema_version":1,"local_date_time":arena["dateTime"],"game_version_xml":arena["clientVersionFromXml"],"match_group":arena["matchGroup"]},
               "quality":trace["quality"],"roster":trace["roster"],"time_deltas":true,"observations":encode_observations(trace.clone()).unwrap()}});
            let log = format!("{log}\n");
            let supplemented = supplement(log.as_bytes(), id, &[path.parent().unwrap().to_path_buf()]).expect("identity not joined");
            let pack = crate::log_pack::pack(&supplemented).unwrap();
            let data = read(&crate::log_pack::unpack(&pack).unwrap()).unwrap();
            assert!(data["battle_meta"]["arena_unique_id"].is_string());
            assert_eq!(data["battle_meta"]["map_id"], arena["mapId"]);
            assert_eq!(data["battle_meta"]["game_type"], arena["gameType"]);
            assert_eq!(data["ship_state"]["positions"], trace["ship_state"]["positions"]);
            if op {
                ops += 1;
                eprintln!(
                    "operation {} {} {} {}",
                    data["quality"]["schema_layout"],
                    data["quality"]["interaction_check"],
                    data["results"]["players"].as_array().map_or(0, Vec::len),
                    pack.len()
                );
                assert_eq!(data["quality"]["result_source"], "commonList");
            } else {
                missing += 1;
                assert!(data["results"].is_null() && data["interactions"].is_null());
                assert!(!data["ship_state"]["positions"].as_array().unwrap().is_empty());
            }
        }
        eprintln!("{ops} operations, {missing} incomplete");
        assert!(ops > 0 && missing > 0);
    }

    #[test]
    fn operations_may_have_buildings_before_the_arena_id() {
        let result = json!({"buildings":"x".repeat(800),"arenaUniqueID":10,"accountDBID":11,"commonList":[],"playersPublicInfo":{}});
        let body = result
            .to_string()
            .replace("\"arenaUniqueID\":10,", "")
            .replace("\"commonList\":", "\"arenaUniqueID\":10,\"commonList\":");
        let mut packet = Vec::new();
        for n in [body.len() as u32 + 4, 0x22, 0, body.len() as u32] {
            packet.extend(n.to_le_bytes());
        }
        packet.extend(body.as_bytes());
        assert!(replay::results(&packet).is_none());
        assert_eq!(operation_results(&packet), Some(result));
        packet.pop();
        assert!(operation_results(&packet).is_none());
    }

    #[test]
    fn identity_is_exact_and_unambiguous() {
        fn read(blocks: &[&str]) -> Option<(String, String)> {
            let mut b = vec![0x12, 0x32, 0x34, 0x11];
            b.extend((blocks.len() as u32).to_le_bytes());
            for s in blocks {
                b.extend((s.len() as u32).to_le_bytes());
                b.extend(s.as_bytes());
            }
            identity(b.as_slice())
        }
        assert_eq!(
            read(&["{}", "", "13.18446744073709551615", "hash"]),
            Some(("13".into(), "18446744073709551615".into()))
        );
        for bad in ["-1.2", "13.0", "0.2", "13.18446744073709551616", "1.2.3", "1.2\nprivate", "01.2"] {
            assert_eq!(read(&["{}", "", bad]), None);
        }
        assert_eq!(read(&["{}", "1.2", "3.4"]), None);
        assert_eq!(identity(&[0x12, 0x32, 0x34, 0x11, 3, 0, 0, 0, 255, 255, 255, 255][..]), None);
    }
}

use crate::{live::replay, upload};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    io::Read,
    path::Path,
};

mod results;

fn decimal(s: &str) -> Option<u64> {
    (!s.starts_with('0') && s.len() <= 20 && s.bytes().all(|b| b.is_ascii_digit())).then(|| s.parse().ok())?
}

// Only the third block is the recording perspective. Never use a vehicle id or a hash as a substitute.
pub fn identity(mut file: impl Read) -> Option<(String, String)> {
    let mut head = [0; 8];
    file.read_exact(&mut head).ok()?;
    if head[..4] != [0x12, 0x32, 0x34, 0x11] || !matches!(u32::from_le_bytes(head[4..].try_into().ok()?), 3 | 4) {
        return None;
    }
    let mut id = None;
    for i in 0..head[4] {
        let mut word = [0; 4];
        file.read_exact(&mut word).ok()?;
        let n = u32::from_le_bytes(word);
        if n > 4 << 20 || (i >= 2 && n > 128) {
            return None;
        }
        if n > 41 {
            if i == 2 || std::io::copy(&mut file.by_ref().take(n.into()), &mut std::io::sink()).ok()? != u64::from(n) {
                return None;
            }
            continue;
        }
        let mut buf = [0; 41];
        let b = &mut buf[..n as usize];
        file.read_exact(b).ok()?;
        if let Some((account, arena)) = std::str::from_utf8(b).ok().and_then(|s| s.split_once('.')) {
            if decimal(account).is_some() && decimal(arena).is_some() {
                if i != 2 || decimal(account)? > i64::MAX as u64 {
                    return None;
                }
                id = Some((account.into(), arena.into()));
            }
        }
    }
    id
}

fn token(v: &Value) -> Option<&str> {
    v.as_str()
        .filter(|s| !s.is_empty() && s.len() <= 96 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"_,. /-".contains(&b)))
}

fn seats(roster: &Value, owner: i64) -> Option<HashMap<i64, i64>> {
    let rows = roster.as_array().filter(|a| !a.is_empty() && a.len() <= 64)?;
    let mut recorders = rows.iter().filter(|r| r["is_self"] == true);
    if owner <= 0 || recorders.next()?["account_id"].as_i64()? != owner || recorders.next().is_some() {
        return None;
    }
    let mut ids = HashSet::new();
    let mut seats = HashMap::new();
    for row in rows {
        let seat = row["seat_id"].as_i64().filter(|id| *id > 0)?;
        if !ids.insert(seat) {
            return None;
        }
        if let Some(account) = row["account_id"].as_i64().filter(|a| *a > 0) {
            if seats.insert(account, seat).is_some() {
                return None;
            }
        }
    }
    Some(seats)
}

/// Also used when a refreshed replay has no results packet to check.
pub fn valid_roster_for(roster: &Value, owner: i64) -> bool {
    seats(roster, owner).is_some()
}

fn parse_id(v: &Value) -> Option<u64> {
    v.as_u64().filter(|n| *n > 0).or_else(|| decimal(v.as_str()?))
}

fn recorded_by(battle: &Value, raw: &Value, arena: &Value, owner: u64) -> Option<()> {
    let mut selves = battle["allies"]["players"].as_array()?.iter().filter(|p| p["is_self"] == true);
    let me = selves.next()?;
    // Lesta puts the vehicles in packet 29. Bind the adapted roster to the header's recorder.
    let source = if crate::live::lesta::is(raw) && raw["vehicles"].is_null() {
        if raw["playerName"] != me["name"] { return None; }
        arena
    } else {
        raw
    };
    let mut vehicles = source["vehicles"].as_array()?.iter().filter(|v| v["relation"] == 0);
    let recorder = vehicles.next()?;
    if selves.next().is_some() || vehicles.next().is_some()
        || battle["enemies"]["players"].as_array()?.iter().any(|p| p["is_self"] == true)
        || me["name"].as_str().filter(|s| !s.is_empty())? != recorder["name"].as_str()?
        || parse_id(&me["ship"]["id"])? != parse_id(&recorder["shipId"])?
        || (!me["account_id"].is_null() && parse_id(&me["account_id"])? != owner)
    {
        return None;
    }
    Some(())
}

/// Nothing in the results packet enters a live prediction. Check the perspective and arena before joining.
pub fn labels(file: &Path, arena: &Value, result: &Value, roster: &Value) -> Option<Value> {
    labels_for(file, arena, result, roster, None)
}

fn labels_for(file: &Path, arena: &Value, result: &Value, roster: &Value, battle: Option<&Value>) -> Option<Value> {
    let raw = replay::header_arena(file)?;
    let (account, id) = identity(std::fs::File::open(file).ok()?)?;
    let expected = decimal(&account)?;
    let seats = seats(roster, expected as i64)?;
    if let Some(battle) = battle {
        recorded_by(battle, &raw, arena, expected)?;
    }
    if raw["dateTime"] != arena["dateTime"]
        || raw["clientVersionFromXml"] != arena["clientVersionFromXml"]
        || parse_id(&result["accountDBID"])? != expected
        || parse_id(&result["arenaUniqueID"])? != decimal(&id)?
    {
        return None;
    }
    let mut labels = result_labels(&raw, result, &seats);
    labels["battle_meta"] = metadata(&raw, &account, &id);
    labels["battle_meta"]["settled_mode"] = json!(crate::arena::group_of(result));
    labels["battle_meta"]["start_utc"] = labels["results"]["start_utc"].clone();
    Some(labels)
}

fn result_labels(raw: &Value, result: &Value, seats: &HashMap<i64, i64>) -> Value {
    results::extract(raw, result, seats).unwrap_or_else(|| {
        if results::known_version(raw) {
            json!({"label_issue":"invalid_rows"})
        } else {
            json!({"schema_layout":"unsupported"})
        }
    })
}

pub fn metadata(raw: &Value, account: &str, id: &str) -> Value {
    let spawn = raw["spawnLocations"].as_object().filter(|v| v.len() == 2).and_then(|v| {
        let code = |k: &str| {
            v.get(k)?
                .as_str()
                .filter(|s| matches!(*s, "UP" | "DOWN" | "UP_LEFT" | "UP_RIGHT" | "DOWN_LEFT" | "DOWN_RIGHT"))
        };
        Some([code("0")?, code("1")?])
    });
    let weather = raw["weatherParams"].as_object().filter(|m| m.len() <= 8).map(|m| {
        m.iter()
            .filter_map(|(k, v)| {
                let list = v.as_array().filter(|a| a.len() <= 8)?;
                (k.len() <= 2 && k.parse::<u8>().is_ok()).then(|| {
                    (
                        k.clone(),
                        json!(list.iter().filter_map(token).filter(|s| s.starts_with("PCOW")).collect::<Vec<_>>()),
                    )
                })
            })
            .collect::<serde_json::Map<_, _>>()
    });
    json!({
        "perspective_account_id":account,"arena_unique_id":id,"raw_id":format!("{account}.{id}"),
        "game_version_exe":token(&raw["clientVersionFromExe"]),"game_version_xml":token(&raw["clientVersionFromXml"]),
        "map_name":token(&raw["mapName"]),"map_id":raw["mapId"].as_u64(),
        "map_border_raw":token(&raw["mapBorder"]).or_else(||token(&raw["mapBorderName"])),
        "spawn_locations_raw":spawn,"game_type_param_id":raw["gameTypeGameParamId"].as_i64(),
        "scenario_ui_category_id":raw["scenarioUiCategoryId"].as_i64(),
        "game_mode":raw["gameMode"].as_i64(),"game_type":token(&raw["gameType"]),"scenario":token(&raw["scenario"]),
        "config_id":raw["scenarioConfigId"].as_u64(),"match_group":token(&raw["matchGroup"]),
        "team_size_config":raw["playersPerTeam"].as_u64().filter(|n|*n<=64),
        "weather_preset":weather
    })
}

fn matches_header(m: &Value, raw: &Value) -> bool {
    m["local_date_time"].as_str().and_then(crate::history::parse_battle_time).is_some()
        && m["local_date_time"] == raw["dateTime"]
        && token(&m["game_version_xml"]).is_some()
        && m["game_version_xml"] == raw["clientVersionFromXml"]
}

// Keep the sparse matrices out of PRLOG1's columns (a column is allocated for *every* frame).
pub(crate) fn settled_line(log: &[u8], line: &str, file: &Path, arena: &Value, result: &Value) -> Option<String> {
    let head: Value = serde_json::from_slice(log.split(|b| *b == b'\n').next().filter(|l| l.len() <= 16 << 20)?).ok()?;
    let r = &head["research"];
    if r["battle_meta"]["schema_version"] != 1 {
        return None;
    }
    let mut data = if matches_header(&r["battle_meta"], arena) {
        labels_for(file, arena, result, &r["roster"], Some(&head["battle"]))
            .unwrap_or_else(|| json!({"battle_meta":{},"label_issue":"unverified_identity"}))
    } else {
        json!({"battle_meta":{},"label_issue":"header_mismatch"})
    };
    let mut text = serde_json::to_string(&data).ok()?;
    if text.len() > 1 << 20 {
        data["interactions"] = Value::Null;
        data["interaction_check"] = json!("size_limit");
        text = serde_json::to_string(&data).ok().filter(|s| s.len() <= 1 << 20)?;
    }
    Some(format!("{},\"research_labels\":{}}}", line.strip_suffix('}')?, json!(text)))
}

/// The three clocks repeat across rows. Keep one delta chain per array, including
/// when battle seconds are absent during loading, pauses and settlement.
fn deltas(trace: &mut Value, decode: bool) -> Option<()> {
    let mut left = 48_000usize;
    for section in ["ship_state", "combat_events"] {
        for list in trace.get_mut(section)?.as_object_mut()?.values_mut() {
            let rows = list.as_array_mut()?;
            left = left.checked_sub(rows.len())?;
            let mut previous = [0_i64; 3];
            for row in rows {
                let prefix = row.as_array_mut()?.get_mut(..3)?;
                for (i, (value, last)) in prefix.iter_mut().zip(&mut previous).enumerate() {
                    if i == 0 && value.is_null() {
                        continue;
                    }
                    let n = value.as_i64()?;
                    let now = if decode { last.checked_add(n)? } else { n };
                    if !(0..=[86400, 86400000, 48000][i]).contains(&now) {
                        return None;
                    }
                    *value = if decode { now } else { now.checked_sub(*last)? }.into();
                    *last = now;
                }
            }
        }
    }
    Some(())
}

pub fn encode_observations(mut trace: Value) -> Option<String> {
    deltas(&mut trace, false)?;
    let text = trace.to_string();
    (text.len() <= 4 << 20).then_some(text)
}

pub fn encode_trace(trace: Value, quality: &mut Value) -> Option<String> {
    encode_with_limit(trace, quality, 4 << 20)
}

// Tiers are only shed under actual pressure. Boundaries, HP, visibility, deaths,
// initial inputs, and the settlement are not candidates.
const SHED: &[&[&str]] = &[
    &[
        "motion",
        "guns",
        "aircraft",
        "conditions",
        "weather",
        "weather_front",
        "weather_limits",
        "vision",
        "depth",
        "smoke",
        "visibility_raw",
        "own_targets",
    ],
    &["attitude", "shots", "consumable_status", "dot"],
    &["positions"],
    &["consumables", "damage_parts"],
    &["damage", "picks", "zones", "score"],
];

fn shed(trace: &mut Value, quality: &mut Value, tier: &[&str], reason: &str) -> Option<bool> {
    let mut changed = false;
    for &name in tier {
        for section in ["ship_state", "combat_events"] {
            let Some(rows) = trace
                .get_mut(section)?
                .get_mut(name)
                .and_then(Value::as_array_mut)
                .filter(|r| !r.is_empty())
            else {
                continue;
            };
            let channels = &mut quality["channels"];
            if !channels.is_null() && !channels.is_object() {
                return None;
            }
            let q = &mut channels[name];
            if !q.is_null() && !q.is_object() {
                return None;
            }
            q["omitted_reason"] = reason.into();
            if q["truncated"] != true {
                q["truncated"] = true.into();
                q["reason"] = reason.into();
                q["truncated_at_sec"] = rows[0][0].clone();
                q["truncated_clock_ms"] = rows[0][1].clone();
            }
            quality["truncated"] = true.into();
            if name == "positions" {
                quality.as_object_mut()?.remove("position_flush");
            }
            rows.clear();
            changed = true;
        }
    }
    Some(changed)
}

fn encode_with_limit(mut trace: Value, quality: &mut Value, limit: usize) -> Option<String> {
    deltas(&mut trace, false)?;
    let mut text = trace.to_string();
    if text.len() <= limit {
        return Some(text);
    }
    if !quality.is_object() {
        return None;
    }
    for tier in SHED {
        if shed(&mut trace, quality, tier, "observation_bytes")? {
            text = trace.to_string();
            if text.len() <= limit {
                return Some(text);
            }
        }
    }
    None
}

/// Replace only a canonical research field. The other bytes, including numeric inputs,
/// must not pass through a second floating point serialization.
fn substitute(head: &str, marker: &str, old: &Value, new: &Value) -> Option<String> {
    let (prefix, rest) = head.rsplit_once(marker)?;
    let mut json = serde_json::Deserializer::from_str(rest).into_iter::<Value>();
    if json.next()?.ok()?.ne(old) {
        return None;
    }
    Some(format!("{prefix}{marker}{new}{}", &rest[json.byte_offset()..]))
}

/// The caller seals only a closed log and checks the final envelope size. This
/// function never writes anything to disk or alters a frame, a label or a model input.
pub fn reduce_for_upload(pack: &[u8]) -> Option<Vec<u8>> {
    let original = crate::log_pack::head(pack).ok()?;
    let line = std::str::from_utf8(&original).ok()?;
    let head: Value = serde_json::from_str(line).ok()?;
    let r = &head["research"];
    if r["battle_meta"]["schema_version"] != 1 || r["time_deltas"] != true || !r["quality"].is_object() {
        return None;
    }
    let mut trace: Value = serde_json::from_str(r["observations"].as_str().filter(|s| s.len() <= 4 << 20)?).ok()?;
    let mut quality = r["quality"].clone();
    if !trace["ship_state"].is_object() || !trace["combat_events"].is_object() {
        return None;
    }
    for tier in SHED {
        if !shed(&mut trace, &mut quality, tier, "upload_bytes")? {
            continue;
        }
        let obs = Value::String(trace.to_string());
        let replacement = substitute(line, ",\"observations\":", &r["observations"], &obs)
            .or_else(|| substitute(line, "{\"observations\":", &r["observations"], &obs))?;
        let replacement = substitute(&replacement, ",\"quality\":", &r["quality"], &quality)?;
        if replacement.len() >= original.len() {
            continue;
        }
        let mut back: Value = serde_json::from_str(&replacement).ok()?;
        if back["research"]["observations"] != obs || back["research"]["quality"] != quality {
            return None;
        }
        back["research"]["observations"] = r["observations"].clone();
        back["research"]["quality"] = r["quality"].clone();
        if back != head {
            return None;
        }
        let bytes = crate::log_pack::with_head(pack, &original, replacement.as_bytes()).ok()?;
        // PRSEAL2 has a 1,140 byte header, 16 bytes per 4 KiB and a 32 byte trailer.
        if bytes.len() + 1140 + 16 * bytes.len().div_ceil(4096) + 32 <= 1 << 20 {
            return Some(bytes);
        }
    }
    None
}

fn expand_seats(inputs: &mut [Value]) -> Option<()> {
    if !inputs.iter().any(|r| r.get("seat_floats").is_some()) {
        return Some(());
    }
    if inputs.len() > 64 {
        return None;
    }
    let mut previous = vec![Value::Null; 64];
    let mut left = 8usize << 20;
    for rev in inputs {
        let patches = rev.as_object_mut()?.remove("seat_floats");
        let seats = rev.get_mut("seats")?.as_array_mut()?;
        if seats.len() > 64 {
            return None;
        }
        let mut seen = [false; 64];
        let mut index = |pair: &Value| {
            let i = usize::try_from(pair[0].as_u64()?).ok()?;
            (!std::mem::replace(seen.get_mut(i)?, true)).then_some(i)
        };
        for pair in seats.iter() {
            let i = index(pair)?;
            if !pair[1].is_object() {
                return None;
            }
            previous[i] = pair[1].clone();
        }
        let Some(patches) = patches else { continue };
        for pair in patches.as_array()?.iter() {
            let i = index(pair)?;
            let seat = previous[i].as_object_mut()?;
            for (k, v) in pair[1].as_object()? {
                match k.as_str() {
                    "score" if v.is_number() => {}
                    "ship_stats"
                        if v.as_array().is_some_and(|a| {
                            a.len() == 4 && seat.get(k).is_some_and(|b| a[0] == b[0]) && a.iter().all(|n| n.is_null() || n.is_number())
                        }) => {}
                    _ => return None,
                }
                *seat.get_mut(k)? = v.clone();
            }
            left = left.checked_sub(previous[i].to_string().len())?;
            seats.push(json!([i, previous[i]]));
        }
        seats.sort_by_key(|p| p[0].as_u64());
    }
    Some(())
}

/// Join just the two optional payloads from an unpacked PRLOG1. Old logs have neither.
pub fn read(log: &[u8]) -> Option<Value> {
    let mut lines = log.split(|b| *b == b'\n');
    let first = lines.next().filter(|l| l.len() <= 16 << 20)?;
    let mut head: Value = serde_json::from_slice(first).ok()?;
    let mut r = head.get_mut("research")?.take();
    if r["battle_meta"]["schema_version"] != 1 || !r["quality"].is_object() {
        return None;
    }
    if let Some(inputs) = r.get_mut("inputs").and_then(Value::as_array_mut) {
        expand_seats(inputs)?;
    }
    let observations = r.as_object_mut()?.remove("observations");
    if let Some(v) = observations.as_ref().and_then(Value::as_str) {
        if v.len() > 4 << 20 {
            return None;
        }
        let mut data: Value = serde_json::from_str(v).ok()?;
        if r["time_deltas"] == true {
            deltas(&mut data, true)?;
        }
        for key in ["ship_state", "combat_events"] {
            r[key] = data.get_mut(key)?.take();
        }
    }
    r["battle_meta"]["legacy_fingerprint"] = json!(upload::battle_of(&head, 0).map(|b| b.fingerprint));
    let mut labels = r
        .as_object_mut()?
        .remove("labels")
        .filter(|v| !v.is_null())
        .or_else(|| head.get_mut("research_replay").filter(|v| !v.is_null()).map(Value::take));
    if let Some(last) = lines.rev().find(|l| !l.is_empty()).filter(|l| l.len() <= 3 << 20) {
        if let Ok(frame) = serde_json::from_slice::<Value>(last) {
            if frame["live"]["settled"] == true {
                if let Some(text) = frame["research_labels"].as_str().filter(|s| s.len() <= 1 << 20) {
                    labels = serde_json::from_str(text).ok();
                }
            }
        }
    }
    if let Some(mut l) = labels {
        r["battle_meta"]
            .as_object_mut()?
            .extend(std::mem::take(l.get_mut("battle_meta")?.as_object_mut()?));
        for k in ["schema_layout", "interaction_check", "label_issue"] {
            r["quality"][k] = l[k].take();
        }
        if l["results"].is_object() {
            r["results"] = l["results"].take();
        }
        r["interactions"] = l["interactions"].take();
    }
    let confirmed = r["results"]["result_source"] == "commonList";
    let issue = r["quality"]["label_issue"].as_str();
    let unsupported = r["quality"]["schema_layout"] == "unsupported";
    let results_status = if confirmed {
        json!({"supported":true,"errors":0,"truncated":false})
    } else if issue == Some("invalid_rows") {
        json!({"supported":true,"errors":1,"reason":"invalid_rows"})
    } else if unsupported {
        json!({"supported":false,"reason":"unsupported_layout"})
    } else {
        json!({"supported":null,"reason":issue.unwrap_or("no_settlement")})
    };
    let check = &r["quality"]["interaction_check"];
    let matrix_status = if check == "size_limit" {
        json!({"supported":true,"truncated":true,"reason":"label_bytes"})
    } else if check == "invalid" || check["outgoing"] == "invalid" || check["incoming"] == "invalid" {
        json!({"supported":true,"errors":1,"reason":"invalid_rows"})
    } else if r["interactions"].is_array() {
        json!({"supported":true,"truncated":false,"errors":0})
    } else if confirmed {
        json!({"supported":null,"reason":"no_verified_layout"})
    } else {
        results_status.clone()
    };
    let channels = &mut r["quality"]["channels"];
    if !channels.is_null() && !channels.is_object() {
        return None;
    }
    channels["results"] = results_status;
    channels["interactions"] = matrix_status;
    r["quality"]["has_result"] = json!(confirmed || r["results"]["result_source"] == "BattleLogic");
    r["quality"]["result_source"] = r["results"]["result_source"].clone();
    r["quality"]["label_confidence"] = json!(if confirmed {
        "settled"
    } else if r["results"]["result_source"] == "BattleLogic" {
        "signal"
    } else {
        "unknown"
    });
    r["quality"]["availability_mask"] = json!(["roster", "ship_state", "combat_events", "results", "interactions"]
        .into_iter()
        .filter(|k| !r[*k].is_null())
        .collect::<Vec<_>>());
    Some(r)
}

/// In operations a large buildings object may precede arenaUniqueID in WG packet 0x22.
/// Only the research/import path uses this extra lookup. Never expose a sighted tag.
pub fn operation_results(stream: &[u8]) -> Option<Value> {
    let mut pos = 0;
    let mut budget = 4usize << 20;
    while let Some(packet) = replay::next_packet(stream, &mut pos) {
        let p = packet.data;
        if packet.kind != 0x22 || p.get(4..6) != Some(b"{\"") {
            continue;
        }
        let n = u32::from_le_bytes(p[..4].try_into().ok()?) as usize;
        if n != p.len() - 4 {
            continue;
        }
        budget = budget.checked_sub(n)?;
        let Ok(mut result) = serde_json::from_slice::<Value>(&p[4..]) else {
            continue;
        };
        if result["playersPublicInfo"].is_object() && result["commonList"].is_array() && parse_id(&result["arenaUniqueID"]).is_some() {
            result.as_object_mut()?.remove(crate::live::lesta::SIGHTED);
            return Some(result);
        }
    }
    None
}

/// Operations have no settled frame. For a missing settlement also try to recover
/// the header identity. Append to the first line without reserializing any original bytes.
pub(crate) fn supplement(log: &[u8], id: &str, dirs: &[std::path::PathBuf]) -> Option<Vec<u8>> {
    if dirs.is_empty() || log.len() > 64 << 20 {
        return None;
    }
    let mut lines = log.split(|b| *b == b'\n');
    let first = lines.next().filter(|s| s.len() <= 8 << 20)?;
    let head: Value = serde_json::from_slice(first).ok()?;
    let r = &head["research"];
    let m = &r["battle_meta"];
    if m["schema_version"] != 1 || r["labels"].is_object() || head.get("research_replay").is_some() {
        return None;
    }
    if let Some(last) = lines.rev().find(|l| !l.is_empty()) {
        if serde_json::from_slice::<Value>(last)
            .ok()
            .is_some_and(|v| v.get("research_labels").is_some())
        {
            return None;
        }
    }
    let file = upload::find_replay(dirs, id)?;
    let raw = replay::header_arena(&file)?;
    if !matches_header(m, &raw) {
        return None;
    }
    let (account, arena_id) = identity(std::fs::File::open(&file).ok()?)?;
    let roster = &r["roster"];
    let owner = decimal(&account)?;
    seats(roster, owner as i64)?;
    let pve = m["match_group"] == "pve" && raw["matchGroup"] == "pve";
    let decoded = (pve || crate::live::lesta::is(&raw)).then(|| replay::read(&file).ok()).flatten();
    let arena = decoded.as_ref().map_or(&raw, |(arena, _)| arena);
    recorded_by(&head["battle"], &raw, arena, owner)?;
    let labels = pve
        .then(|| {
            let (_, stream) = decoded.as_ref()?;
            let results = replay::results(stream).or_else(|| operation_results(stream))?;
            labels_for(&file, arena, &results, roster, Some(&head["battle"]))
        })
        .flatten()
        .unwrap_or_else(|| json!({"battle_meta":metadata(&raw,&account,&arena_id)}));
    let bytes = serde_json::to_vec(&labels).ok()?;
    if bytes.len() > 1 << 20 || log.len() + bytes.len() + 32 > 64 << 20 {
        return None;
    }
    let mut out = first.strip_suffix(b"}")?.to_vec();
    out.extend_from_slice(b",\"research_replay\":");
    out.extend(bytes);
    out.extend_from_slice(&log[first.len() - 1..]);
    Some(out)
}
