//! tempArenaInfo.json / .wowsreplay header parsing (ported from ApeRadar arena.ts).
use anyhow::{bail, Context, Result};
use serde::Deserialize;
use std::path::Path;

const MAX_JSON: usize = 4 << 20;
const MAGIC: [u8; 4] = [0x12, 0x32, 0x34, 0x11];

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Arena {
    pub vehicles: Vec<Vehicle>,
    #[serde(default)]
    pub match_group: Option<String>,
    #[serde(default)]
    pub players_per_team: Option<u64>,
    #[serde(default)]
    pub date_time: Option<String>,
    #[serde(default)]
    pub map_name: Option<String>,
    #[serde(default)]
    pub map_display_name: Option<String>,
    #[serde(default)]
    pub player_name: Option<String>,
    /// "15,11,0,13699633": selects the entity definitions for live decoding.
    #[serde(default)]
    pub client_version_from_xml: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Vehicle {
    pub id: i64,
    pub name: String,
    /// 0 = self, 1 = ally, 2 = enemy
    pub relation: i64,
    #[serde(deserialize_with = "id_string")]
    pub ship_id: String,
}

fn id_string<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    match v {
        serde_json::Value::Number(n) if n.is_u64() => Ok(n.to_string()),
        serde_json::Value::String(s) if !s.is_empty() && s.len() <= 20 && s.bytes().all(|b| b.is_ascii_digit()) => Ok(s),
        _ => Err(serde::de::Error::custom("shipId 格式无效")),
    }
}

/// A player name starting with `:` marks a game-spawned bot.
pub fn is_bot_name(name: &str) -> bool {
    name.starts_with(':')
}

impl Vehicle {
    pub fn is_bot(&self) -> bool {
        is_bot_name(&self.name)
    }
    pub fn is_ally(&self) -> bool {
        self.relation <= 1
    }
}

pub fn random(group: Option<&str>, per_team: Option<u64>) -> bool {
    group == Some("pvp") && per_team.is_none_or(|n| n == 12)
}

/// Kept in the history: random battles without game-spawned bots, ranked ones (shown as not fitted for), and clan
/// battles, which stay out of the stats, the personal correction and the seen table (`counted_json`; user, 2026-12-17).
pub fn recorded(group: Option<&str>, per_team: Option<u64>) -> bool {
    random(group, per_team) || matches!(group, Some("ranked" | "clan"))
}

/// An operation (行动): not in the history, but its log is kept for the upload alone (user, 2026-12-17, "普通剧情是行动不是指人机";
pub fn operation(group: Option<&str>) -> bool {
    group == Some("pve")
}

/// The mode the server says a finished battle was, `commonList[5]` of its results, as a `matchGroup`: the header calls
pub fn group_of(results: &serde_json::Value) -> Option<&'static str> {
    Some(match results["commonList"][5].as_i64()? {
        0 => "pvp",
        1 => "training",
        2 => "cooperative",
        4 => "ranked",
        6 => "pve",
        8 => "clan",
        9 => "event",
        10 => "brawl",
        _ => return None,
    })
}

/// The arena block of a finished replay told by its results (`group_of`); one whose code is unknown keeps its header's.
pub fn settle_group(arena: &mut serde_json::Value, results: &serde_json::Value) {
    if let (Some(group), Some(a)) = (group_of(results), arena.as_object_mut()) {
        a.insert("matchGroup".into(), group.into());
    }
}

/// `random` of an arena block as JSON (a replay's header).
pub fn random_json(arena: &serde_json::Value) -> bool {
    random(arena["matchGroup"].as_str(), arena["playersPerTeam"].as_u64())
}

/// Whether any vehicle in an arena JSON block is a bot.
pub fn has_bots_json(arena: &serde_json::Value) -> bool {
    arena["vehicles"].as_array().is_some_and(|vs| vs.iter().any(|v| v["name"].as_str().is_some_and(is_bot_name)))
}

/// A random battle with human players only (eligible for personal-correction learning).
pub fn human_random_json(arena: &serde_json::Value) -> bool {
    random_json(arena) && !has_bots_json(arena)
}

/// `recorded` of an arena block as JSON (a replay's header), excluding bot-filled random battles.
pub fn recorded_json(arena: &serde_json::Value) -> bool {
    recorded(arena["matchGroup"].as_str(), arena["playersPerTeam"].as_u64()) && !(random_json(arena) && has_bots_json(arena))
}

/// Has a row in the stats (战绩): what is recorded, but for clan battles: they are played on borrowed accounts, and
/// winners and losers get the same experience each.
pub fn counted_json(arena: &serde_json::Value) -> bool {
    recorded_json(arena) && arena["matchGroup"] != "clan"
}

impl Arena {
    pub fn random(&self) -> bool {
        random(self.match_group.as_deref(), self.players_per_team)
    }
    pub fn has_bots(&self) -> bool {
        self.vehicles.iter().any(Vehicle::is_bot)
    }
    pub fn clan(&self) -> bool {
        self.match_group.as_deref() == Some("clan")
    }
    pub fn recorded(&self) -> bool {
        recorded(self.match_group.as_deref(), self.players_per_team) && !(self.random() && self.has_bots())
    }
}

/// Accepts raw arena JSON or a replay whose header holds it at offset 12.
pub fn parse_arena_bytes(bytes: &[u8]) -> Result<Arena> {
    let json = if bytes.len() >= 4 && bytes[..4] == MAGIC {
        if bytes.len() < 12 {
            bail!("回放文件尚未写入完成，请稍后重试");
        }
        let size = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
        if !(2..=MAX_JSON).contains(&size) {
            bail!("回放阵容块大小无效");
        }
        if bytes.len() < size + 12 {
            bail!("回放文件的阵容块不完整，请稍后重试");
        }
        &bytes[12..12 + size]
    } else {
        if bytes.len() > MAX_JSON {
            bail!("阵容 JSON 文件超过 4 MB 上限");
        }
        bytes
    };
    let text = String::from_utf8_lossy(json);
    let arena: Arena = serde_json::from_str(text.trim_start_matches('\u{feff}').trim()).context("文件不是有效的阵容 JSON 或 .wowsreplay 回放")?;
    if arena.vehicles.is_empty() || arena.vehicles.len() > 128 {
        bail!("阵容格式不匹配：vehicles 列表为空或过长");
    }
    Ok(arena)
}

/// come from the roster the game writes first into the battle's temp.korablireplay, and until it has, this fails and the
/// caller looks again.
pub fn read_arena(path: &Path) -> Result<Arena> {
    let bytes = std::fs::read(path).with_context(|| format!("读取失败: {}", path.display()))?;
    parse_arena_bytes(&bytes).or_else(|e| lesta_arena(path, &bytes).ok_or(e))
}

fn lesta_arena(path: &Path, bytes: &[u8]) -> Option<Arena> {
    let mut arena: serde_json::Value = serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes)).ok()?;
    if !crate::live::lesta::is(&arena) || arena.get("vehicles").is_some() {
        return None;
    }
    let temp = crate::game::live_replay(path);
    let mut stream = std::fs::read(&temp).ok()?;
    crate::live::lesta::adapt(&mut arena, &mut stream, None);
    let filled = parse_arena_bytes(&serde_json::to_vec(&arena).ok()?).ok()?;
    eprintln!("莱服阵容文件没有 vehicles，从 {}（{} 字节）的名单补了 {} 人", temp.display(), stream.len(), filled.vehicles.len());
    Some(filled)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_and_replay_header() {
        let json = br#"{"vehicles":[{"id":1000,"name":"a","relation":0,"shipId":4279154384},{"id":1001,"name":":bot:","relation":2,"shipId":"123"}],"matchGroup":"pvp"}"#;
        let a = parse_arena_bytes(json).unwrap();
        assert_eq!(a.vehicles[0].ship_id, "4279154384");
        assert!(a.vehicles[1].is_bot());
        let mut replay = MAGIC.to_vec();
        replay.extend_from_slice(&[1, 0, 0, 0]);
        replay.extend_from_slice(&(json.len() as u32).to_le_bytes());
        replay.extend_from_slice(json);
        replay.extend_from_slice(b"binary tail");
        assert_eq!(parse_arena_bytes(&replay).unwrap().vehicles.len(), 2);
    }

    #[test]
    fn random_ranked_and_clan_battles_are_recorded() {
        let kept = |group: &str, per_team: Option<u64>| {
            let json = serde_json::json!({ "vehicles": [{ "id": 1, "name": "a", "relation": 0, "shipId": 1 }], "matchGroup": group, "playersPerTeam": per_team });
            let typed = parse_arena_bytes(json.to_string().as_bytes()).unwrap().recorded();
            assert_eq!(typed, recorded_json(&json), "{group} {per_team:?}");
            typed
        };
        assert!(kept("pvp", Some(12)) && kept("pvp", None) && kept("ranked", Some(7)) && kept("clan", Some(7)));
        // but a clan battle has no row in the stats
        let of = |group: &str| serde_json::json!({ "vehicles": [], "matchGroup": group, "playersPerTeam": 7 });
        assert!(counted_json(&of("ranked")) && !counted_json(&of("clan")));
        assert!(!kept("pvp", Some(1)) && !kept("pvp", Some(9)));
        assert!(["cooperative", "pve", "event", "brawl"].iter().all(|g| !kept(g, Some(12))));
        assert!(!random(Some("ranked"), Some(7)));
    }

    #[test]
    fn the_results_tell_the_mode() {
        let header = || serde_json::json!({ "vehicles": [{ "id": 1, "name": "a", "relation": 0, "shipId": 1 }], "matchGroup": "pvp", "playersPerTeam": 12 });
        let told = |code: serde_json::Value| {
            let mut arena = header();
            settle_group(&mut arena, &serde_json::json!({ "commonList": [1, 4622, 1797344620, 0, 9, code] }));
            arena
        };
        assert!(recorded_json(&header()));
        let room = told(1.into());
        assert_eq!(room["matchGroup"], "training");
        assert!(!random_json(&room) && !recorded_json(&room) && !counted_json(&room));
        assert!(recorded_json(&told(0.into())) && random_json(&told(0.into())));
        let ranked = told(4.into());
        assert!(!random_json(&ranked) && counted_json(&ranked));
        assert!(!counted_json(&told(8.into())) && recorded_json(&told(8.into())));
        assert!([2, 6, 9, 10].iter().all(|c| !recorded_json(&told((*c).into()))));
        // a code nobody has seen, or none: the header's
        assert_eq!([told(3.into()), told(serde_json::Value::Null)].map(|a| a["matchGroup"].clone()), ["pvp", "pvp"]);
        let mut bare = header();
        settle_group(&mut bare, &serde_json::json!({}));
        assert_eq!(bare, header());
    }

    #[test]
    fn bot_padded_random_battles_are_told_from_human_ones() {
        let make = |group: &str, per_team: u64, names: &[&str]| {
            let vehicles: Vec<_> = names.iter().enumerate().map(|(i, n)| serde_json::json!({ "id": i + 1, "name": n, "relation": i % 2 * 2, "shipId": 1 })).collect();
            serde_json::json!({ "vehicles": vehicles, "matchGroup": group, "playersPerTeam": per_team })
        };
        let human = make("pvp", 12, &["Player_01", "Player_02"]);
        let padded = make("pvp", 12, &["Player_01", ":Bot_01:"]);
        let room = make("pvp", 1, &["Player_01"]);
        let coop = make("cooperative", 9, &["Player_01", ":Bot_01:"]);
        let ranked = make("ranked", 7, &["Player_01", "Player_02"]);

        for (v, r, bots, hum, rec) in [
            (&human, true, false, true, true),
            (&padded, true, true, false, false),
            (&room, false, false, false, false),
            (&coop, false, true, false, false),
            (&ranked, false, false, false, true),
        ] {
            let typed = parse_arena_bytes(v.to_string().as_bytes()).unwrap();
            assert_eq!((typed.random(), typed.has_bots(), typed.recorded()), (r, bots, rec));
            assert_eq!((random_json(v), has_bots_json(v), human_random_json(v), recorded_json(v)), (r, bots, hum, rec));
        }
    }
}
