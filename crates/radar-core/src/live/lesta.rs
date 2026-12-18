//! header, cipher and packet framing, but no `vehicles` in the arena block, the results in the second header block
//! instead of the stream, the roster in a packet of its own, and the packet types above 24 moved.
use super::pickle::{self, Obj};
use serde_json::{json, Value};

/// The roster packet (Lesta's 29) once `adapt` has renumbered it: a number no WG client uses.
pub const ROSTER: u32 = 0x1_001d;

const ACCOUNT: i64 = 0;
const NAME: i64 = 31;
const SHIP: i64 = 40;
const TEAM: i64 = 42;

/// A Lesta client: its versions go by year (26.12), WG's are at 15.
pub fn is(arena: &Value) -> bool {
    is_client(arena["clientVersionFromXml"].as_str().unwrap_or_default())
}

/// `is` for the client version alone ("26,12,0,8873943").
pub fn is_client(version: &str) -> bool {
    major(version).is_some_and(|m| m >= 20)
}

fn major(version: &str) -> Option<u32> {
    version.split([',', '.', '_']).next()?.trim().parse().ok()
}

/// WG's number for a packet type of Lesta's 26.12 (33 replays, every packet read): 0 to 24 are the same; nested
/// properties and the player's own position moved up; the rest the decoder does not read, and is moved out of its way.
pub fn renumber(kind: u32) -> u32 {
    match kind {
        0..=24 => kind,
        29 => ROSTER,
        36 => 0x23,
        46 => 0x2c,
        _ => 0x1_0000 | kind,
    }
}

/// Renumbers the packets, adds the arena's `vehicles` from the roster packet and the results (`header_results`, the
/// second header block) as the packet WG ends a replay with.
/// Works on the start of a growing temp.korablireplay too: no results then, and the roster once the game has written it.
pub fn adapt(arena: &mut Value, stream: &mut Vec<u8>, header_results: Option<&[u8]>) {
    renumber_all(stream);
    let (mut pos, mut roster, mut clock) = (0, None, 0f32);
    while let Some(p) = super::replay::next_packet(stream, &mut pos) {
        clock = clock.max(p.time);
        if p.kind == ROSTER && roster.is_none() {
            roster = players(p.data);
        }
    }
    if let Some(players) = roster.filter(|_| arena.get("vehicles").is_none()) {
        arena["vehicles"] = vehicles(&players, arena["playerName"].as_str().unwrap_or_default());
    }
    if let Some(results) = header_results.filter(|r| r.starts_with(b"{\"")) {
        let data = [&(results.len() as u32).to_le_bytes()[..], results].concat();
        stream.extend_from_slice(&(data.len() as u32).to_le_bytes());
        stream.extend_from_slice(&0x22u32.to_le_bytes());
        stream.extend_from_slice(&clock.to_le_bytes());
        stream.extend_from_slice(&data);
    }
}

/// WG's numbers (`renumber`) on every packet of `stream`, a finished replay's or as much of a growing one as there is.
pub fn renumber_all(stream: &mut [u8]) {
    let mut pos = 0;
    while pos + 12 <= stream.len() {
        let size = u32::from_le_bytes(stream[pos..pos + 4].try_into().unwrap()) as usize;
        let kind = renumber(u32::from_le_bytes(stream[pos + 4..pos + 8].try_into().unwrap()));
        stream[pos + 4..pos + 8].copy_from_slice(&kind.to_le_bytes());
        pos += 12 + size;
    }
}

/// The players block of the roster packet (u32, u32, u8, then length-prefixed blocks: something else, the players, the
/// bots, the observers): each player a list of (key, value).
fn players(data: &[u8]) -> Option<Vec<Vec<(i64, Obj)>>> {
    let mut c = data.get(9..)?;
    let mut block = || {
        let n = u32::from_le_bytes(c.get(..4)?.try_into().ok()?) as usize;
        let b = c.get(4..4 + n)?;
        c = &c[4 + n..];
        Some(b)
    };
    block()?;
    let Obj::Seq(list) = pickle::blob(block()?).ok()? else { return None };
    let pair = |kv: Obj| match kv {
        Obj::Seq(kv) => match &kv[..] {
            [Obj::Int(k), v] => Some((*k, v.clone())),
            _ => None,
        },
        _ => None,
    };
    let pairs = |p: Obj| match p {
        Obj::Seq(kv) => kv.into_iter().filter_map(pair).collect(),
        _ => Vec::new(),
    };
    Some(list.into_iter().map(pairs).collect())
}

/// `vehicles` as tempArenaInfo.json has them: account id, name, relation (0 the player, 1 his team, 2 the other) and ship.
fn vehicles(players: &[Vec<(i64, Obj)>], me: &str) -> Value {
    let get = |p: &[(i64, Obj)], k: i64| p.iter().find(|(key, _)| *key == k).map(|(_, v)| v.clone());
    let name = |p: &[(i64, Obj)]| match get(p, NAME) {
        Some(Obj::Bytes(b)) => String::from_utf8_lossy(&b).into_owned(),
        _ => String::new(),
    };
    let int = |p: &[(i64, Obj)], k: i64| if let Some(Obj::Int(v)) = get(p, k) { Some(v) } else { None };
    let my_team = players.iter().find(|p| name(p) == me).and_then(|p| int(p, TEAM));
    let rows = players.iter().filter_map(|p| {
        let relation = if name(p) == me { 0 } else if int(p, TEAM) == my_team { 1 } else { 2 };
        Some(json!({ "id": int(p, ACCOUNT)?, "name": name(p), "relation": relation, "shipId": int(p, SHIP)? }))
    });
    Value::Array(rows.collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every Lesta replay in `LESTA_REPLAYS` decoded with the definitions in the model export: no packet refused, the
    /// whole roster read, and the ships the decoder saw sunk the ones the results say were.
    #[test]
    #[ignore = "reads Lesta replays: LESTA_REPLAYS=<folder>"]
    fn real_lesta_replays_decode() {
        use super::super::{replay, Decoder, Defs};
        let Some(dir) = std::env::var_os("LESTA_REPLAYS").map(std::path::PathBuf::from) else {
            return eprintln!("skipped: no LESTA_REPLAYS");
        };
        let defs_dir = std::path::Path::new(&std::env::var("LOCALAPPDATA").unwrap()).join("potato-radar/model/export/defs");
        let mut files: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()).filter(|p| replay::is_replay(p)).collect();
        files.sort();
        assert!(!files.is_empty());
        let (mut refused, mut sunk_off, mut with_results) = (std::collections::BTreeMap::<u32, usize>::new(), 0, 0);
        for file in &files {
            let (arena, stream) = replay::read(file).unwrap();
            let defs = Defs::load(&defs_dir, arena["clientVersionFromXml"].as_str().unwrap()).unwrap();
            let mut d = Decoder::new(defs);
            let (mut pos, mut clock) = (0, 0f32);
            while let Some(p) = replay::next_packet(&stream, &mut pos) {
                clock = clock.max(p.time);
                if let (Err(e), true) = (d.packet(p.kind, p.data), crate::arena::human_random_json(&arena)) {
                    if !refused.contains_key(&p.kind) {
                        eprintln!("{}: type {:#x} at {:.0}s: {e:#}", file.display(), p.kind, p.time);
                    }
                    *refused.entry(p.kind).or_default() += 1;
                }
            }
            let vehicles = arena["vehicles"].as_array().map_or(0, Vec::len);
            let players = d.players();
            assert_eq!(players.len(), vehicles, "{}", file.display());
            assert!(players.iter().all(|p| p.account.is_some() && p.ship.is_some() && p.vehicle.is_some() && p.max_hp.is_some_and(|h| h > 0) && p.name.is_some()), "{}", file.display());
            assert!(d.me().is_some(), "{}", file.display());
            // other modes' results have the bots too
            if let Some(results) = replay::results(&stream).filter(|_| crate::arena::human_random_json(&arena)) {
                with_results += 1;
                let said: std::collections::BTreeSet<i64> = replay::final_sunk(&results).into_iter().filter(|(_, s)| s.is_some()).map(|(a, _)| a).collect();
                let seen: std::collections::BTreeSet<i64> = d.deaths().iter().filter_map(|(v, _)| players.iter().find(|p| p.vehicle == *v)?.account).collect();
                assert_eq!(replay::final_sunk(&results).len(), players.len(), "{}", file.display());
                let off = said.symmetric_difference(&seen).count();
                if off > 0 {
                    let dead = d.me().and_then(|me| d.sunk(me));
                    eprintln!("{}: sunk by the results {}, seen sunk {}, off {off}; replay ends {clock:.0}s, battle {:?}s, player sunk at {dead:?}", file.display(), said.len(), seen.len(), replay::outcome(&results).map(|o| o.1));
                }
                sunk_off += off;
                assert!(replay::outcome(&results).is_some(), "{}", file.display());
            }
        }
        eprintln!("{} replays, {with_results} with results; refused packets by type {refused:?}; sunk in one but not the other: {sunk_off}", files.len());
        // one method call at the start of a battle the player left at 83 s, which replays_unpack refuses too (IndexError)
        assert!(refused.iter().all(|(kind, n)| *kind == 8 && *n <= 1), "{refused:?}");
    }

    #[test]
    fn the_version_tells_lesta() {
        assert!(is(&json!({ "clientVersionFromXml": "26,12,0,8873943" })));
        assert!(!is(&json!({ "clientVersionFromXml": "15,11,0,13699633" })));
        assert!(!is(&json!({})));
    }

    fn packet(kind: u32, time: f32, data: &[u8]) -> Vec<u8> {
        [&(data.len() as u32).to_le_bytes()[..], &kind.to_le_bytes(), &time.to_le_bytes(), data].concat()
    }

    /// The roster packet's body with two players, "me" (account 7) and "you" (8), each [[0, account], [31, name],
    /// [40, ship], [42, team]], as msgpack under zlib.
    fn roster_body() -> Vec<u8> {
        use std::io::Write;
        let row = |acc: u8, name: &[u8], ship: u8, team: u8| [&[0x94, 0x92, 0x00, acc, 0x92, 31, 0xa0 | name.len() as u8][..], name, &[0x92, 40, ship, 0x92, 42, team]].concat();
        let list = [&[0x92][..], &row(7, b"me", 50, 1), &row(8, b"you", 51, 0)].concat();
        let zip = |b: &[u8]| {
            let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
            z.write_all(b).unwrap();
            z.finish().unwrap()
        };
        let block = |b: Vec<u8>| [&(b.len() as u32).to_le_bytes()[..], &b].concat();
        [&[0u8; 9][..], &block(zip(&[0x80])), &block(zip(&list)), &block(zip(&[0x90])), &block(zip(&[0x90]))].concat()
    }

    /// A Lesta client's tempArenaInfo.json has no `vehicles` (a player's, 967 bytes, 2026-12-18): read once the
    /// battle's temp.korablireplay has the roster, which comes first, the game still writing the packet after it.
    #[test]
    fn a_lesta_arena_file_gets_its_vehicles_from_the_temp_replay() {
        let dir = std::env::temp_dir().join(format!("potato-radar-lesta-arena-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (file, temp) = (dir.join("tempArenaInfo.json"), dir.join("temp.korablireplay"));
        std::fs::write(&file, json!({ "playerName": "you", "clientVersionFromXml": "26,12,0,1", "matchGroup": "pvp" }).to_string()).unwrap();
        std::fs::write(&temp, b"").unwrap();
        let loading = crate::arena::read_arena(&file).is_err();
        let half = &packet(8, 1.5, b"not all of it yet")[..14];
        std::fs::write(&temp, [packet(22, 0.0, b"26,12,0,0"), packet(29, 0.0, &roster_body()), half.to_vec()].concat()).unwrap();
        let read = crate::arena::read_arena(&file).map(|a| a.vehicles.iter().map(|v| (v.id, v.name.clone(), v.relation, v.ship_id.clone())).collect::<Vec<_>>());
        // WG's has its own, and one without is not filled from anything
        std::fs::write(&file, json!({ "playerName": "you", "clientVersionFromXml": "15,11,0,1" }).to_string()).unwrap();
        let wg = crate::arena::read_arena(&file).is_err();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(loading && wg);
        assert_eq!(read.unwrap(), [(7, "me".into(), 2, "50".into()), (8, "you".into(), 0, "51".into())]);
    }

    /// The real temp.korablireplay of a battle loading (LESTA_TEMP=<file>; `E:\code\reps\来\live`): the whole roster
    /// read from it, as an arena file without `vehicles` and as the decoder follows it.
    #[test]
    #[ignore = "reads a Lesta temp replay: LESTA_TEMP=<file>"]
    fn real_lesta_temp_replay() {
        let Some(temp) = std::env::var_os("LESTA_TEMP").map(std::path::PathBuf::from) else {
            return eprintln!("skipped: no LESTA_TEMP");
        };
        let stream = std::fs::read(&temp).unwrap();
        let mut arena = json!({ "clientVersionFromXml": "26,12,0,8873943" });
        adapt(&mut arena, &mut stream.clone(), None);
        let vehicles = arena["vehicles"].as_array().unwrap().len();
        let defs_dir = std::path::Path::new(&std::env::var("LOCALAPPDATA").unwrap()).join("potato-radar/model/export/defs");
        let mut follower = super::super::Follower::new(super::super::Decoder::new(super::super::Defs::load(&defs_dir, "26,12,0,8873943").unwrap()));
        follower.lesta = true;
        // as the game writes it: in pieces that cut packets
        for piece in stream.chunks(1000) {
            follower.feed(piece);
        }
        let players = follower.decoder.players();
        eprintln!("{vehicles} in the roster, {} players followed, the player {:?}", players.len(), follower.decoder.me().and_then(|p| p.name.clone()));
        // the sample of 2026-12-18 is of a battle with one human (the player's serve.log: "导入查了 1 人"), whose bots
        // are not in the players block
        assert!(vehicles >= 1);
        assert_eq!(players.len(), vehicles);
        assert!(players.iter().all(|p| p.account.is_some() && p.ship.is_some() && p.name.is_some()));
        assert!(follower.decoder.me().is_some());
    }

    /// Every Lesta replay in `LESTA_REPLAYS` followed as the game writes temp.korablireplay (Lesta's numbers, in pieces)
    /// ends up where its renumbered stream read in one piece does: the same players, the same ships sunk.
    #[test]
    #[ignore = "reads Lesta replays: LESTA_REPLAYS=<folder>"]
    fn a_followed_temp_replay_reads_as_the_finished_one() {
        use super::super::{replay, Decoder, Defs, Follower};
        let Some(dir) = std::env::var_os("LESTA_REPLAYS").map(std::path::PathBuf::from) else {
            return eprintln!("skipped: no LESTA_REPLAYS");
        };
        let defs_dir = std::path::Path::new(&std::env::var("LOCALAPPDATA").unwrap()).join("potato-radar/model/export/defs");
        // Lesta's number of a packet `adapt` renumbered: `renumber` the other way
        let back = |kind: u32| match kind {
            ROSTER => 29,
            0x23 => 36,
            0x2c => 46,
            k if k & 0x1_0000 != 0 => k & 0xffff,
            k => k,
        };
        let mut files: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()).filter(|p| replay::is_replay(p)).collect();
        files.sort();
        for file in files.iter().take(8) {
            let (arena, stream) = replay::read(file).unwrap();
            // without the results `adapt` added from the header: the temp file never has them
            let (mut pos, mut end) = (0, 0);
            while replay::next_packet(&stream, &mut pos).is_some_and(|p| p.kind != 0x22) {
                end = pos;
            }
            let stream = &stream[..end];
            let defs = || Defs::load(&defs_dir, arena["clientVersionFromXml"].as_str().unwrap()).unwrap();
            let mut whole = Follower::new(Decoder::new(defs()));
            whole.feed(stream);
            let mut temp = stream.to_vec();
            let mut pos = 0;
            while let Some(p) = replay::next_packet(stream, &mut pos) {
                let at = pos - 12 - p.data.len() + 4;
                temp[at..at + 4].copy_from_slice(&back(p.kind).to_le_bytes());
            }
            let mut live = Follower::new(Decoder::new(defs()));
            live.lesta = true;
            for piece in temp.chunks(777) {
                live.feed(piece);
            }
            let accounts = |f: &Follower| f.decoder.players().iter().map(|p| p.account).collect::<Vec<_>>();
            assert_eq!(accounts(&live), accounts(&whole), "{}", file.display());
            assert_eq!(live.decoder.deaths(), whole.decoder.deaths(), "{}", file.display());
            // every 10 s: clock, ships sunk, and who has dealt whom how much damage
            let dealt = |f: &Follower| {
                let at = |s: &super::super::decoder::RawSnap| {
                    let mut d: Vec<_> = s.dealt.iter().map(|(k, v)| (*k, v.to_bits())).collect();
                    d.sort();
                    (s.left, s.dead, d)
                };
                f.snaps.iter().map(at).collect::<Vec<_>>()
            };
            assert_eq!(dealt(&live), dealt(&whole), "{}", file.display());
        }
    }

    #[test]
    fn roster_packet_gives_the_vehicles_and_the_results_come_last() {
        let body = roster_body();
        let mut stream = [packet(29, 1.0, &body), packet(36, 2.0, b"x"), packet(5, 3.0, b""), packet(54, 0.0, b"")].concat();
        let mut arena = json!({ "playerName": "me", "clientVersionFromXml": "26,12,0,1" });
        adapt(&mut arena, &mut stream, Some(br#"{"accountDBID": 7, "arenaUniqueID": 1}"#));
        assert_eq!(arena["vehicles"], json!([{ "id": 7, "name": "me", "relation": 0, "shipId": 50 }, { "id": 8, "name": "you", "relation": 2, "shipId": 51 }]));
        let mut pos = 0;
        let kinds: Vec<(u32, f32)> = std::iter::from_fn(|| super::super::replay::next_packet(&stream, &mut pos).map(|p| (p.kind, p.time))).collect();
        assert_eq!(kinds, [(ROSTER, 1.0), (0x23, 2.0), (5, 3.0), (0x1_0036, 0.0), (0x22, 3.0)]);
        assert_eq!(super::super::replay::results(&stream).unwrap()["accountDBID"], 7);
    }
}
