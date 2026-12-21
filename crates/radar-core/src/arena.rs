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

/// A player name starting with `:` marks a game-spawned bot (`:` is not allowed in human nicknames).
pub fn is_bot_name(name: &str) -> bool {
    name.trim().starts_with(':')
}

/// An in-game StreamerMode placeholder (`Player_000`..`Player_999`): reused for a different account every battle,
/// while keeping `vehicles[].id`, `shipId`, `relation`, and the raw replay roster intact.
pub fn is_streamer_alias(name: &str) -> bool {
    name.strip_prefix("Player_").is_some_and(|n| n.len() == 3 && n.bytes().all(|b| b.is_ascii_digit()))
}

/// A localisation-key bot name used in operation / event battles (e.g. `IDS_OP_10_EN_0101`, `IDS_BER_TR_1`).
/// Legal human nicknames can share this shape (e.g. `IDS_SNIPER`), so only apply it in modes that spawn key-named bots.
pub fn is_key_bot_name(name: &str) -> bool {
    name.trim()
        .strip_prefix("IDS_")
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_'))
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

/// Any PvE mode (`pve`, `pve_premade`, `pve_tutorial`, ...), compared case-insensitively after trimming.
/// Separate from `operation` (which controls the upload path).
pub fn pve_group(group: Option<&str>) -> bool {
    let Some(g) = group.map(str::trim) else { return false };
    g.eq_ignore_ascii_case("pve") || g.get(..4).is_some_and(|p| p.eq_ignore_ascii_case("pve_"))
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
    /// A battle of Lesta's client (its version, not the region a setting or a guess gave): which ship table it reads.
    pub fn lesta(&self) -> bool {
        self.client_version_from_xml.as_deref().is_some_and(crate::live::lesta::is_client)
    }
    pub fn random(&self) -> bool {
        random(self.match_group.as_deref(), self.players_per_team)
    }
    pub fn has_bots(&self) -> bool {
        self.vehicles.iter().any(Vehicle::is_bot)
    }
    pub fn clan(&self) -> bool {
        self.match_group.as_deref() == Some("clan")
    }
    /// Modes that spawn localisation-key bots: PvE modes (`pve`, `pve_*`) and `event`
    /// (compared case-insensitively after trimming).
    pub fn key_bots(&self) -> bool {
        let group = self.match_group.as_deref();
        pve_group(group) || group.is_some_and(|g| g.trim().eq_ignore_ascii_case("event"))
    }
    /// Whether a live-roster seat is a bot (`:` everywhere, plus localisation-key names in `key_bots` modes).
    /// The player's own seat (`relation == 0`) is never a bot, whatever his name.
    /// Use only on the live battle path; never in history, prune, seen, digest, or recorded checks.
    pub fn bot_vehicle(&self, vehicle: &Vehicle) -> bool {
        vehicle.relation != 0 && (is_bot_name(&vehicle.name) || (self.key_bots() && is_key_bot_name(&vehicle.name)))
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
    parse_arena_bytes(&bytes).or_else(|e| lesta_arena(path, &bytes).or_else(|| finished_lesta(path, &bytes)).ok_or(e))
}

/// A finished Lesta replay: its header has no `vehicles` either, they are in its own stream's roster (`replay::read`).
fn finished_lesta(path: &Path, bytes: &[u8]) -> Option<Arena> {
    if !bytes.starts_with(&MAGIC) {
        return None;
    }
    let (arena, _) = crate::live::replay::read(path).ok()?;
    parse_arena_bytes(&serde_json::to_vec(&arena).ok()?).ok()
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

    #[test]
    fn is_bot_name_matches_colon_only_and_key_bot_matches_ids() {
        assert!(is_bot_name(":Moore:"));
        assert!(is_bot_name(" :Moore: "));
        assert!(!is_bot_name("IDS_SNIPER"));
        assert!(!is_bot_name("IDS_OP_CONVOY_FLAGSHIP"));
        assert!(!is_bot_name("IDS_BER_TR_1"));
        assert!(!is_bot_name("Player_01"));

        assert!(is_key_bot_name("IDS_OP_CONVOY_FLAGSHIP"));
        assert!(is_key_bot_name("IDS_BER_TR_1"));
        assert!(is_key_bot_name(" IDS_BER_TR_1 "));
        assert!(is_key_bot_name("IDS_SNIPER"));
        assert!(!is_key_bot_name("IDS_"));
        assert!(!is_key_bot_name("IDS_Sniper"));
        assert!(!is_key_bot_name(":Moore:"));
        assert!(!is_key_bot_name("Player_01"));
    }

    #[test]
    fn pve_group_matches_pve_and_pve_underscore_case_insensitively() {
        assert!(pve_group(Some("pve")));
        assert!(pve_group(Some("PVE")));
        assert!(pve_group(Some(" pve ")));
        assert!(pve_group(Some("pve_premade")));
        assert!(pve_group(Some("pve_tutorial")));
        assert!(pve_group(Some("PVE_TUTORIAL")));
        assert!(!pve_group(Some("pvp")));
        assert!(!pve_group(Some("event")));
        assert!(!pve_group(Some("pve2")));
        assert!(!pve_group(None));
    }

    #[test]
    fn pvp_human_ids_sniper_is_recorded_and_not_a_bot() {
        let json = serde_json::json!({
            "vehicles": [
                { "id": 1, "name": "IDS_SNIPER", "relation": 0, "shipId": 1 },
                { "id": 2, "name": "Player_02", "relation": 2, "shipId": 1 }
            ],
            "matchGroup": "pvp",
            "playersPerTeam": 12
        });
        let arena = parse_arena_bytes(json.to_string().as_bytes()).unwrap();
        assert!(arena.recorded());
        assert!(!arena.has_bots());
        assert!(!arena.bot_vehicle(&arena.vehicles[0]));
        assert!(arena.bot_vehicle(&Vehicle { id: 9, name: " :Moore: ".into(), relation: 2, ship_id: "1".into() }));

        for group in ["PVP", " ranked ", "Clan"] {
            let other = Arena { match_group: Some(group.into()), ..arena.clone() };
            assert!(!other.bot_vehicle(&other.vehicles[0]), "{group} must not treat IDS_SNIPER as key bot");
        }
    }

    #[test]
    fn event_arena_bot_seat_matches_key_and_colon_bots() {
        let json = serde_json::json!({
            "vehicles": [
                { "id": 1, "name": "Ally1", "relation": 0, "shipId": 1 },
                { "id": 2, "name": "IDS_BER_TR_1", "relation": 2, "shipId": 1 }
            ],
            "matchGroup": "event",
            "playersPerTeam": 12
        });
        let arena = parse_arena_bytes(json.to_string().as_bytes()).unwrap();
        assert!(arena.bot_vehicle(&arena.vehicles[1]));
        assert!(arena.bot_vehicle(&Vehicle { id: 9, name: " :Moore: ".into(), relation: 2, ship_id: "1".into() }));
        assert!(!arena.bot_vehicle(&arena.vehicles[0]));

        // the player himself, named like a key, is never a bot, while an enemy sharing that key name still is (B9)
        let same_name = parse_arena_bytes(
            br#"{"matchGroup":"event","vehicles":[{"id":1,"name":"IDS_BER_TR_1","relation":0,"shipId":1},{"id":2,"name":"IDS_BER_TR_1","relation":2,"shipId":1}]}"#,
        )
        .unwrap();
        assert!(!same_name.bot_vehicle(&same_name.vehicles[0]));
        assert!(same_name.bot_vehicle(&same_name.vehicles[1]));
    }

    #[test]
    fn key_bots_only_in_pve_and_event_modes() {
        let base = parse_arena_bytes(br#"{"vehicles":[{"id":1,"name":"Ally1","relation":0,"shipId":1}]}"#).unwrap();
        let enemy_key = Vehicle { id: 2, name: "IDS_SNIPER".into(), relation: 2, ship_id: "1".into() };
        for group in [Some("brawl"), Some("cooperative"), Some("training"), Some("pvp"), Some("ranked"), Some("clan"), Some(""), None] {
            let arena = Arena { match_group: group.map(str::to_string), ..base.clone() };
            assert!(!arena.bot_vehicle(&enemy_key), "{group:?} must not treat IDS_SNIPER as key bot");
        }
        for group in ["event", " EVENT ", "pve", "PVE_premade"] {
            let arena = Arena { match_group: Some(group.to_string()), ..base.clone() };
            assert!(arena.bot_vehicle(&enemy_key), "{group:?} must treat IDS_SNIPER as key bot");
        }
    }

    #[test]
    fn own_seat_is_never_bot_even_with_colon_prefix() {
        for group in ["pvp", "event"] {
            let json = serde_json::json!({
                "matchGroup": group,
                "vehicles": [
                    { "id": 1, "name": ":Self:", "relation": 0, "shipId": 1 },
                    { "id": 2, "name": ":Bot:", "relation": 2, "shipId": 1 }
                ]
            });
            let arena = parse_arena_bytes(json.to_string().as_bytes()).unwrap();
            assert!(!arena.bot_vehicle(&arena.vehicles[0]), "{group}: own seat must never be bot");
            assert!(arena.bot_vehicle(&arena.vehicles[1]), "{group}: enemy colon bot must be bot");
        }
    }
}
